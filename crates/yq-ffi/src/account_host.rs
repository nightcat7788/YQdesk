//! Account authentication, multi-device binding, cloud metadata/WOL sync, and
//! same-account Ed25519 peer mutual trust (`account.json` & `account_peers.json`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iroh::{EndpointId, SecretKey};
use yq_core::directory::{
    AccountBindDeviceRequest, AccountDeviceMetaRequest, DeviceRow, Directory, DirectoryError,
    HttpDirectory,
};
use yq_core::settings::{
    AccountPeersFile, AccountPeersStore, AccountSessionFile, AccountSessionStore, SettingsStore,
    WolBinding,
};
use yq_core::transport::controlled::AccountAccess;

use crate::auth_store::{
    BUILTIN_SERVER_URL, effective_registration_code, save_network, save_short_id,
};
use crate::controlled_host::ControlledBridge;
use crate::presence_host::{LanDiscoveryCache, apply_directory_devices_with_lan};
use crate::state::{
    AccountSnapshot, AppState, current_platform, local_host_name, normalize_short_id, unix_ms_now,
};
use crate::wol_host;

const MAX_ALIAS_CHARS: usize = 64;
const ON_DEMAND_PEER_REFRESH_COOLDOWN: Duration = Duration::from_secs(5);
const ON_DEMAND_PEER_REFRESH_TIMEOUT: Duration = Duration::from_millis(1_800);

static ON_DEMAND_PEER_REFRESH_GATE: Mutex<Option<HashMap<PathBuf, Instant>>> = Mutex::new(None);

fn owner_sync_root(data_dir: &Path) -> PathBuf {
    #[cfg(test)]
    {
        data_dir.join("_test_service_root")
    }
    #[cfg(not(test))]
    {
        let _ = data_dir;
        crate::service_host::program_data_root()
    }
}

fn normalize_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_owned()
}

fn validate_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let candidate = if trimmed.is_empty() {
        BUILTIN_SERVER_URL
    } else {
        trimmed
    };
    if (!candidate.starts_with("http://") && !candidate.starts_with("https://"))
        || HttpDirectory::new(candidate, "").is_err()
    {
        return Err(
            "服务器地址格式无效：请填写 http:// 或 https:// 开头的完整地址（例如 https://desktop.homedns.net）"
                .to_owned(),
        );
    }
    Ok(candidate.to_owned())
}

fn validate_username_input(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let valid = (3..=64).contains(&trimmed.len())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'@'));
    if !valid {
        return Err("用户名需为 3~64 位 ASCII 字母、数字或 _ . - @".to_owned());
    }
    Ok(trimmed.to_owned())
}

fn validate_password_input(raw: &str) -> Result<(), String> {
    let len = raw.chars().count();
    if !(8..=128).contains(&len) {
        return Err("密码长度需为 8~128 个字符".to_owned());
    }
    Ok(())
}

fn map_account_error(err: DirectoryError, is_register: bool, is_login: bool) -> String {
    match err {
        DirectoryError::Status(400) => {
            "请求参数格式无效（用户名 3~64 位，密码 8~128 位）".to_owned()
        }
        DirectoryError::Status(401) if is_register => {
            "注册码无效或已被拒绝，请检查服务器注册码".to_owned()
        }
        DirectoryError::Status(401) if is_login => {
            "用户名或密码错误（或尝试过于频繁，请稍后再试）".to_owned()
        }
        DirectoryError::Status(401) => "登录状态已过期，请重新登录".to_owned(),
        DirectoryError::Status(404) => "未找到目标设备或该设备不属于当前账号".to_owned(),
        DirectoryError::Status(409) => "该用户名已被注册，请更换用户名或直接登录".to_owned(),
        DirectoryError::Http(_) | DirectoryError::Config(_) => {
            "无法连接目录服务器，请检查服务器地址与网络".to_owned()
        }
        other => format!("账号服务请求失败：{other}"),
    }
}

/// Loads persisted `account.json`, `account_peers.json`, and `settings.json`
/// account flags into `AppState` after a live change by the service owner.
pub fn sync_account_state_from_disk(data_dir: &Path, state: &Arc<AppState>) {
    let settings = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let session = AccountSessionStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let peers = AccountPeersStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();

    state.update(|s| {
        s.security.account_auto_trust = settings.account_auto_trust;
        s.security.account_require_password = settings.account_require_password;
        s.security.account_prompt_only = settings.account_prompt_only.unwrap_or(settings.auth_dual);
        project_account(&mut s.account, &settings, session, peers);
    });
}

/// Keep display metadata only. Never park a session token or a peer key
/// list in the UI state, and preserve the busy and live status fields.
pub(crate) fn project_account(
    account: &mut AccountSnapshot,
    settings: &yq_core::settings::SettingsFile,
    session: AccountSessionFile,
    peers: AccountPeersFile,
) {
    account.logged_in = session.is_logged_in();
    account.this_device_bound =
        peers.this_device_bound || (account.logged_in && session.device_bound);
    account.username = if account.logged_in {
        session.username
    } else {
        String::new()
    };
    account.auto_trust_peers = settings.account_auto_trust;
    account.require_password = settings.account_require_password;
    account.peer_count = if account.this_device_bound {
        peers.peer_endpoint_ids.len()
    } else {
        0
    };
}

/// Evaluates whether `data_dir` currently holds an active logged-in
/// `account.json` whose normalized `server_url` matches `settings.json` (and,
/// when present, `account_peers.json`).
pub fn has_valid_account_peer_context(
    settings: &yq_core::settings::SettingsFile,
    session: &AccountSessionFile,
    peers: &AccountPeersFile,
) -> bool {
    if !session.is_logged_in() || !peers.this_device_bound {
        return false;
    }
    let acct_url = normalize_url(&session.server_url);
    let settings_url = normalize_url(&settings.server_url);
    if acct_url.is_empty()
        || settings_url.is_empty()
        || !acct_url.eq_ignore_ascii_case(&settings_url)
    {
        return false;
    }
    let peers_url = normalize_url(&peers.server_url);
    if !peers_url.is_empty() && !peers_url.eq_ignore_ascii_case(&acct_url) {
        return false;
    }
    if !peers.username.trim().is_empty() && peers.username.trim() != session.username.trim() {
        return false;
    }
    true
}

/// Immediately clears expired/revoked local `account.json` and
/// `account_peers.json` when the directory server rejects an account token with
/// HTTP 401, updating `AppState` and LAN/directory caches.
pub(crate) fn clear_invalid_account_session(
    data_dir: &Path,
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
    lan_cache: Option<&LanDiscoveryCache>,
) {
    if let Ok(store) = AccountSessionStore::open(data_dir) {
        let _ = store.clear();
    }
    if let Ok(peers) = AccountPeersStore::open(data_dir) {
        let _ = peers.clear();
    }
    state.update(|s| {
        s.account.logged_in = false;
        s.account.username.clear();
        s.account.this_device_bound = false;
        s.account.peer_count = 0;
        s.account.status_message = "账号会话已失效，请重新登录".to_owned();
        s.account.status_kind = "error".to_owned();
    });
    if let Some(cache) = lan_cache {
        cache.clear_directory_base();
        cache.sync_to_state(data_dir, state, controlling_short_id);
    }
    crate::service_ipc::sync_owner_account_from_user_dir(data_dir, &owner_sync_root(data_dir));
}

/// Evaluates whether `remote` is admitted for passwordless `permission::CONTROL`
/// via same-account Ed25519 peer mutual trust.
///
/// Admits ONLY when:
/// - `settings.account_auto_trust == true`
/// - `settings.account_require_password == false`
/// - `settings.auth_dual == false`
/// - `account.json` is still actively logged in and its normalized `server_url`
///   matches `settings.json` (and `account_peers.json`)
/// - `account_peers.json` records `this_device_bound == true` AND lists `remote`
#[cfg(test)]
pub fn is_same_account_trusted_peer(data_dir: &Path, remote: &EndpointId) -> bool {
    is_same_account_trusted_peer_with_local(data_dir, None, remote)
}

pub fn is_same_account_trusted_peer_with_local(
    data_dir: &Path,
    local_id: Option<&EndpointId>,
    remote: &EndpointId,
) -> bool {
    let settings = match SettingsStore::open(data_dir).and_then(|s| s.load()) {
        Ok(s) => s,
        Err(_) => return false,
    };
    // The independent confirmation path verifies both endpoints against the live directory.
    if !settings.account_auto_trust
        || settings.account_require_password
        || settings.auth_dual
        || settings.account_prompt_only == Some(true)
    {
        return false;
    }
    let session = match AccountSessionStore::open(data_dir).and_then(|s| s.load()) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if !session.is_logged_in() || !session.device_bound || session.expires_unix_ms <= unix_ms_now()
    {
        return false;
    }
    let acct_url = normalize_url(&session.server_url);
    let settings_url = normalize_url(&settings.server_url);
    if acct_url.is_empty()
        || settings_url.is_empty()
        || !acct_url.eq_ignore_ascii_case(&settings_url)
    {
        return false;
    }

    let peers = AccountPeersStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    if has_valid_account_peer_context(&settings, &session, &peers) && peers.contains_peer(remote) {
        return true;
    }

    // Rate-limited on-demand `/api/v1/account/devices` refresh when a newly
    // bound same-account peer dials in before the 30s background poll fires.
    if !try_acquire_on_demand_refresh_slot(data_dir) {
        return false;
    }
    let Some(refreshed) = refresh_account_peers_on_demand(data_dir, &settings, &session, local_id)
    else {
        return false;
    };
    has_valid_account_peer_context(&settings, &session, &refreshed)
        && refreshed.contains_peer(remote)
}

/// A separate account policy takes precedence over dual authentication only
/// when the directory currently binds both authenticated endpoints to this owner.
pub(crate) async fn verified_account_access(
    data_dir: &Path,
    local: EndpointId,
    remote: EndpointId,
    confirm: bool,
) -> Option<AccountAccess> {
    let settings_store = SettingsStore::open(data_dir).ok()?;
    let account_store = AccountSessionStore::open(data_dir).ok()?;
    let session = account_store.load().ok()?;
    let settings = settings_store.load().ok()?;
    let applies = |s: &yq_core::settings::SettingsFile| {
        s.account_auto_trust
            && !s.account_require_password
            && (s.auth_dual || confirm)
            && s.account_prompt_only.unwrap_or(s.auth_dual) == confirm
            && urls_match(&s.server_url, &session.server_url)
            && session.expires_unix_ms > unix_ms_now()
    };
    if local == remote || !session.is_logged_in() || !session.device_bound || !applies(&settings) {
        return None;
    }
    let known = AccountPeersStore::open(data_dir)
        .and_then(|s| s.load())
        .is_ok_and(|peers| {
            has_valid_account_peer_context(&settings, &session, &peers)
                && peers.contains_peer(&remote)
        });
    if !known && !try_acquire_on_demand_refresh_slot(data_dir) {
        return None;
    }
    let code = effective_registration_code(&session.server_url, &settings.registration_code);
    let directory = HttpDirectory::new(&session.server_url, &code).ok()?;
    let rows = tokio::time::timeout(
        ON_DEMAND_PEER_REFRESH_TIMEOUT,
        directory.account_devices(&session.session_token),
    )
    .await
    .ok()?
    .ok()?;
    let bound = |id: EndpointId| {
        let key = id.to_string();
        rows.iter().any(|r| r.account_bound && r.public_key == key)
    };
    if !bound(local)
        || !bound(remote)
        || account_store.load().ok()? != session
        || !applies(&settings_store.load().ok()?)
    {
        return None;
    }
    Some(if confirm {
        AccountAccess::Confirm
    } else {
        AccountAccess::Direct
    })
}

fn try_acquire_on_demand_refresh_slot(data_dir: &Path) -> bool {
    let key = std::fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let now = Instant::now();
    let mut guard = ON_DEMAND_PEER_REFRESH_GATE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() > 64 {
        map.retain(|_, ts| now.saturating_duration_since(*ts) < Duration::from_secs(60));
    }
    if let Some(last) = map.get(&key)
        && now.saturating_duration_since(*last) < ON_DEMAND_PEER_REFRESH_COOLDOWN
    {
        return false;
    }
    map.insert(key, now);
    true
}

fn refresh_account_peers_on_demand(
    data_dir: &Path,
    settings: &yq_core::settings::SettingsFile,
    session: &AccountSessionFile,
    local_id: Option<&EndpointId>,
) -> Option<AccountPeersFile> {
    let server_url = session.server_url.trim().to_owned();
    let reg_code = effective_registration_code(&server_url, &settings.registration_code);
    let token = session.session_token.clone();
    let local_pk = local_id.map(ToString::to_string);
    let local_sid = settings
        .short_id
        .as_deref()
        .map(normalize_short_id)
        .filter(|s| !s.is_empty());
    if local_pk.is_none() && local_sid.is_none() {
        return None;
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("yq-acct-peer-refresh".into())
        .spawn(move || {
            let outcome = (|| -> Result<Vec<DeviceRow>, DirectoryError> {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| DirectoryError::Config(e.to_string()))?;
                let dir = HttpDirectory::new(&server_url, &reg_code)?;
                rt.block_on(async {
                    tokio::time::timeout(
                        ON_DEMAND_PEER_REFRESH_TIMEOUT,
                        dir.account_devices(&token),
                    )
                    .await
                    .map_err(|_| DirectoryError::Config("on-demand peer refresh timeout".into()))?
                })
            })();
            let _ = tx.send(outcome);
        });
    if spawned.is_err() {
        return None;
    }

    let rows = match rx.recv_timeout(Duration::from_millis(2_100)) {
        Ok(Ok(rows)) => rows,
        Ok(Err(DirectoryError::Status(401))) => {
            if let Ok(store) = AccountSessionStore::open(data_dir) {
                let _ = store.clear();
            }
            if let Ok(peers_store) = AccountPeersStore::open(data_dir) {
                let _ = peers_store.clear();
            }
            return None;
        }
        _ => return None,
    };

    let self_row = rows.iter().find(|r| match local_pk.as_deref() {
        Some(pk) => r.public_key == pk,
        None => local_sid
            .as_deref()
            .is_some_and(|sid| normalize_short_id(&r.short_id) == sid),
    });
    let this_device_bound = self_row.is_some_and(|r| r.account_bound);
    let self_row_pk = self_row.map(|r| r.public_key.as_str()).unwrap_or("");
    let self_row_sid = self_row
        .map(|r| normalize_short_id(&r.short_id))
        .unwrap_or_default();

    let mut peer_ids: Vec<String> = if this_device_bound {
        rows.iter()
            .filter(|r| {
                r.account_bound
                    && !r.public_key.is_empty()
                    && r.public_key != self_row_pk
                    && (self_row_sid.is_empty() || normalize_short_id(&r.short_id) != self_row_sid)
            })
            .map(|r| r.public_key.clone())
            .collect()
    } else {
        Vec::new()
    };
    peer_ids.sort();
    peer_ids.dedup();

    let next = if this_device_bound {
        AccountPeersFile {
            server_url: if settings.server_url.trim().is_empty() {
                session.server_url.clone()
            } else {
                settings.server_url.clone()
            },
            username: session.username.clone(),
            this_device_bound: true,
            updated_unix_ms: unix_ms_now(),
            peer_endpoint_ids: peer_ids,
        }
    } else {
        AccountPeersFile::default()
    };
    if let Ok(peers_store) = AccountPeersStore::open(data_dir) {
        let _ = peers_store.save(&next);
    }
    crate::service_ipc::sync_owner_account_from_user_dir(data_dir, &owner_sync_root(data_dir));
    Some(next)
}

/// Projects server `DeviceRow`s into `AppState`, refreshes `account_peers.json`
/// (immediately clearing it whenever this device is no longer bound), syncs
/// `account.json`'s `device_bound` flag, and merges cloud WOL bindings into
/// `settings.json`.
#[cfg(test)]
pub fn apply_account_devices_and_peers(
    data_dir: &Path,
    local_public_key: &str,
    local_short_id: Option<&str>,
    rows: Vec<DeviceRow>,
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
) {
    apply_account_devices_and_peers_with_lan(
        data_dir,
        local_public_key,
        local_short_id,
        rows,
        state,
        controlling_short_id,
        None,
    );
}

pub(crate) fn apply_account_devices_and_peers_with_lan(
    data_dir: &Path,
    local_public_key: &str,
    local_short_id: Option<&str>,
    rows: Vec<DeviceRow>,
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
    lan_cache: Option<&LanDiscoveryCache>,
) {
    let session = AccountSessionStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let logged_in = session.is_logged_in();

    let (this_device_bound, self_short_id) = match rows.iter().find(|r| {
        (!r.public_key.is_empty() && r.public_key == local_public_key)
            || local_short_id.is_some_and(|sid| !sid.is_empty() && sid == r.short_id)
    }) {
        Some(r) => (logged_in && r.account_bound, Some(r.short_id.clone())),
        None => (false, None),
    };

    let mut peer_ids: Vec<String> = if this_device_bound {
        rows.iter()
            .filter(|r| {
                r.account_bound && !r.public_key.is_empty() && r.public_key != local_public_key
            })
            .map(|r| r.public_key.clone())
            .collect()
    } else {
        Vec::new()
    };
    peer_ids.sort();
    peer_ids.dedup();
    let peer_count = peer_ids.len();

    // Persist `account_peers.json` when changed (always immediately clearing
    // when this device is unbound or logged out so passwordless trust is revoked right away).
    if let Ok(peers_store) = AccountPeersStore::open(data_dir) {
        let existing = peers_store.load().unwrap_or_default();
        if existing.this_device_bound != this_device_bound
            || existing.peer_endpoint_ids != peer_ids
            || (this_device_bound && existing.username != session.username)
        {
            let next = if this_device_bound {
                let configured_url = SettingsStore::open(data_dir)
                    .and_then(|s| s.load())
                    .map(|s| s.server_url)
                    .unwrap_or_default();
                let server_url = if configured_url.trim().is_empty() {
                    session.server_url.clone()
                } else {
                    configured_url
                };
                AccountPeersFile {
                    server_url,
                    username: session.username.clone(),
                    this_device_bound: true,
                    updated_unix_ms: unix_ms_now(),
                    peer_endpoint_ids: peer_ids,
                }
            } else {
                AccountPeersFile::default()
            };
            let _ = peers_store.save(&next);
        }
    }

    // Keep `account.json`'s `device_bound` flag aligned with server truth.
    if session.is_logged_in() && session.device_bound != this_device_bound {
        let mut updated = session;
        updated.device_bound = this_device_bound;
        if let Ok(store) = AccountSessionStore::open(data_dir) {
            let _ = store.save(&updated);
        }
    }

    // Sync cloud WOL bindings for account-bound remote devices into `settings.json`.
    let cloud_bound_rows: Vec<(String, String, String, String)> = rows
        .iter()
        .filter(|r| r.account_bound)
        .map(|r| {
            (
                normalize_short_id(&r.short_id),
                r.wol_mac.trim().to_owned(),
                r.wol_broadcast.trim().to_owned(),
                r.name.trim().to_owned(),
            )
        })
        .collect();
    if !cloud_bound_rows.is_empty() {
        let _rmw = crate::auth_store::lock_settings_rmw();
        if let Ok(store) = SettingsStore::open(data_dir)
            && let Ok(mut settings) = store.load()
        {
            let mut changed = false;
            for (sid, mac, broadcast, name) in &cloud_bound_rows {
                if sid.is_empty() {
                    continue;
                }
                if !mac.is_empty() {
                    let desired = WolBinding {
                        mac: mac.clone(),
                        broadcast: broadcast.clone(),
                        name: name.clone(),
                    };
                    if settings.wol_bindings.get(sid) != Some(&desired) {
                        settings.wol_bindings.insert(sid.clone(), desired);
                        changed = true;
                    }
                } else if settings.wol_bindings.remove(sid).is_some() {
                    changed = true;
                }
            }
            if changed {
                let _ = store.save(&settings);
                wol_host::sync_wol_state(state, &settings.wol_bindings);
            }
        }
    }

    // Also update local device_id if the server returned our own row.
    let resolved_local_id = self_short_id.as_deref().or(local_short_id);
    apply_directory_devices_with_lan(
        state,
        controlling_short_id,
        resolved_local_id,
        rows,
        lan_cache,
        Some(data_dir),
    );

    state.update(|s| {
        s.account.this_device_bound = this_device_bound;
        s.account.peer_count = peer_count;
    });
    crate::service_ipc::sync_owner_account_from_user_dir(data_dir, &owner_sync_root(data_dir));
}

/// Manages asynchronous account commands from `yq_ffi_dispatch_json`.
pub struct AccountHost {
    runtime: tokio::runtime::Handle,
    data_dir: PathBuf,
    secret_key: SecretKey,
    state: Arc<AppState>,
    controlled: Arc<ControlledBridge>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    lan_cache: Arc<LanDiscoveryCache>,
    busy: Arc<AtomicBool>,
}

struct BusyGuard {
    flag: Arc<AtomicBool>,
    state: Arc<AppState>,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
        self.state.update(|s| s.account.busy = false);
    }
}

impl AccountHost {
    pub(crate) fn new(
        runtime: tokio::runtime::Handle,
        data_dir: PathBuf,
        secret_key: SecretKey,
        state: Arc<AppState>,
        controlled: Arc<ControlledBridge>,
        controlling_short_id: Arc<Mutex<Option<String>>>,
        lan_cache: Arc<LanDiscoveryCache>,
    ) -> Self {
        Self {
            runtime,
            data_dir,
            secret_key,
            state,
            controlled,
            controlling_short_id,
            lan_cache,
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    fn try_begin_busy(&self, message: &str) -> Result<BusyGuard, String> {
        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("正在处理账号操作，请稍候".to_owned());
        }
        self.state.update(|s| {
            s.account.busy = true;
            s.account.status_message = message.to_owned();
            s.account.status_kind = "info".to_owned();
        });
        Ok(BusyGuard {
            flag: Arc::clone(&self.busy),
            state: Arc::clone(&self.state),
        })
    }

    fn set_error(&self, msg: String) -> Result<String, String> {
        self.state.update(|s| {
            s.account.status_message = msg.clone();
            s.account.status_kind = "error".to_owned();
        });
        Err(msg)
    }

    /// Registers a new account, persists `account.json`, optionally binds this
    /// machine (NEVER calling `publish` so `YQdeskService` `EndpointAddr` is
    /// untouched), and refreshes the cloud device list.
    pub fn register(
        &self,
        server_url: String,
        registration_code: String,
        username: String,
        password: String,
        bind_this_device: bool,
    ) -> Result<String, String> {
        self.auth_flow(
            true,
            server_url,
            registration_code,
            username,
            password,
            bind_this_device,
        )
    }

    /// Logs in to an existing account, persists `account.json`, optionally
    /// binds this machine (NEVER calling `publish`), and refreshes devices.
    pub fn login(
        &self,
        server_url: String,
        registration_code: String,
        username: String,
        password: String,
        bind_this_device: bool,
    ) -> Result<String, String> {
        self.auth_flow(
            false,
            server_url,
            registration_code,
            username,
            password,
            bind_this_device,
        )
    }

    fn auth_flow(
        &self,
        is_register: bool,
        server_url: String,
        registration_code: String,
        username: String,
        password: String,
        bind_this_device: bool,
    ) -> Result<String, String> {
        let url = match validate_server_url(&server_url) {
            Ok(u) => u,
            Err(e) => return self.set_error(e),
        };
        let username = match validate_username_input(&username) {
            Ok(u) => u,
            Err(e) => return self.set_error(e),
        };
        if let Err(e) = validate_password_input(&password) {
            return self.set_error(e);
        }
        let guard = self.try_begin_busy(if is_register {
            "正在注册账号…"
        } else {
            "正在登录账号…"
        })?;

        let data_dir = self.data_dir.clone();
        let secret_key = self.secret_key.clone();
        let state = Arc::clone(&self.state);
        let controlled = Arc::clone(&self.controlled);
        let controlling_short_id = Arc::clone(&self.controlling_short_id);
        let lan_cache = Arc::clone(&self.lan_cache);

        self.runtime.spawn(async move {
            let _guard = guard;

            let existing_settings = SettingsStore::open(&data_dir)
                .and_then(|s| s.load())
                .unwrap_or_default();
            let raw_reg = if registration_code.trim().is_empty() {
                existing_settings.registration_code.as_str()
            } else {
                registration_code.trim()
            };
            let effective_reg_code = effective_registration_code(&url, raw_reg);

            if let Err(err) = save_network(&data_dir, &url, &effective_reg_code) {
                state.update(|s| {
                    s.account.status_message = err;
                    s.account.status_kind = "error".to_owned();
                });
                return;
            }
            lan_cache.clear_directory_base();
            state.update(|s| {
                s.server_url = url.clone();
                s.registration_code = effective_reg_code.clone();
            });

            let dir = match HttpDirectory::new(&url, &effective_reg_code) {
                Ok(d) => d,
                Err(err) => {
                    let msg = map_account_error(err, is_register, !is_register);
                    state.update(|s| {
                        s.account.status_message = msg;
                        s.account.status_kind = "error".to_owned();
                    });
                    return;
                }
            };

            let reply = if is_register {
                dir.account_register(&username, &password, &effective_reg_code)
                    .await
            } else {
                dir.account_login(&username, &password).await
            };
            let reply = match reply {
                Ok(r) => r,
                Err(err) => {
                    let msg = map_account_error(err, is_register, !is_register);
                    state.update(|s| {
                        s.account.status_message = msg;
                        s.account.status_kind = "error".to_owned();
                    });
                    return;
                }
            };

            let mut session = AccountSessionFile {
                server_url: url.clone(),
                username: reply.username.clone(),
                session_token: reply.session_token.clone(),
                expires_unix_ms: reply.expires_unix_ms,
                device_bound: false,
            };
            if let Ok(store) = AccountSessionStore::open(&data_dir) {
                let _ = store.save(&session);
            }
            state.update(|s| {
                s.account.logged_in = true;
                s.account.username = reply.username.clone();
                s.account.this_device_bound = false;
            });

            let auth_dir = dir.with_account_token(reply.session_token.clone());
            let mut bind_warning: Option<String> = None;
            if bind_this_device {
                match bind_local_device_inner(
                    &data_dir,
                    &secret_key,
                    &auth_dir,
                    &reply.session_token,
                    &effective_reg_code,
                    &state,
                )
                .await
                {
                    Ok(_) => {
                        session.device_bound = true;
                        if let Ok(store) = AccountSessionStore::open(&data_dir) {
                            let _ = store.save(&session);
                        }
                    }
                    Err(err) => {
                        bind_warning = Some(err);
                    }
                }
            }

            if let Ok(rows) = auth_dir.account_devices(&reply.session_token).await {
                let local_pk = secret_key.public().to_string();
                let local_id = resolve_local_short_id(&data_dir, &state);
                apply_account_devices_and_peers_with_lan(
                    &data_dir,
                    &local_pk,
                    local_id.as_deref(),
                    rows,
                    &state,
                    &controlling_short_id,
                    Some(&lan_cache),
                );
            }

            controlled.reload_presence();

            let (msg, kind) = match bind_warning {
                Some(warn) => (format!("账号已登录，但绑定本机失败：{warn}"), "error"),
                None if is_register && bind_this_device => {
                    ("注册并登录成功，已绑定本机".to_owned(), "ok")
                }
                None if is_register => ("注册并登录成功".to_owned(), "ok"),
                None if bind_this_device => ("登录成功，已绑定本机".to_owned(), "ok"),
                None => ("登录成功".to_owned(), "ok"),
            };
            state.update(|s| {
                s.account.status_message = msg;
                s.account.status_kind = kind.to_owned();
            });
        });

        Ok(if is_register {
            "正在注册账号…".to_owned()
        } else {
            "正在登录账号…".to_owned()
        })
    }

    /// Immediately fetches the latest account/directory device list from the
    /// server (both online and offline devices) without waiting for the 30s
    /// heartbeat timer.
    pub fn refresh_devices(&self) -> Result<String, String> {
        let session = AccountSessionStore::open(&self.data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();
        if session.is_logged_in() {
            let data_dir = self.data_dir.clone();
            let secret_key = self.secret_key.clone();
            let state = Arc::clone(&self.state);
            let controlling_short_id = Arc::clone(&self.controlling_short_id);
            let lan_cache = Arc::clone(&self.lan_cache);
            self.runtime.spawn(async move {
                let settings = SettingsStore::open(&data_dir)
                    .and_then(|s| s.load())
                    .unwrap_or_default();
                let url = if session.server_url.trim().is_empty() {
                    settings.server_url.trim().to_owned()
                } else {
                    session.server_url.trim().to_owned()
                };
                if url.is_empty() {
                    return;
                }
                if let Ok(dir) = HttpDirectory::new(&url, &settings.registration_code) {
                    match dir.account_devices(&session.session_token).await {
                        Ok(rows) => {
                            let local_pk = secret_key.public().to_string();
                            let local_id = resolve_local_short_id(&data_dir, &state);
                            apply_account_devices_and_peers_with_lan(
                                &data_dir,
                                &local_pk,
                                local_id.as_deref(),
                                rows,
                                &state,
                                &controlling_short_id,
                                Some(&lan_cache),
                            );
                        }
                        Err(DirectoryError::Status(401)) => {
                            clear_invalid_account_session(
                                &data_dir,
                                &state,
                                &controlling_short_id,
                                Some(&lan_cache),
                            );
                        }
                        Err(_) => {}
                    }
                }
            });
        }
        self.controlled.reload_presence();
        Ok("正在同步最新设备状态…".to_owned())
    }

    /// Logs out immediately: clears `account.json` and `account_peers.json`
    /// synchronously (revoking passwordless peer trust right away), resets
    /// `AppState`, and invalidates the server session in the background.
    pub fn logout(&self) -> Result<String, String> {
        let prev = AccountSessionStore::open(&self.data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();

        if let Ok(store) = AccountSessionStore::open(&self.data_dir) {
            let _ = store.clear();
        }
        if let Ok(peers) = AccountPeersStore::open(&self.data_dir) {
            let _ = peers.clear();
        }

        self.state.update(|s| {
            s.account.logged_in = false;
            s.account.username.clear();
            s.account.this_device_bound = false;
            s.account.peer_count = 0;
            s.account.busy = false;
            s.account.status_message = "已退出登录".to_owned();
            s.account.status_kind = "ok".to_owned();
        });
        self.lan_cache.clear_directory_base();
        self.lan_cache
            .sync_to_state(&self.data_dir, &self.state, &self.controlling_short_id);
        self.controlled.reload_presence();

        if prev.is_logged_in() && !prev.server_url.trim().is_empty() {
            let url = prev.server_url;
            let token = prev.session_token;
            self.runtime.spawn(async move {
                if let Ok(dir) = HttpDirectory::new(&url, "") {
                    let _ = dir.account_logout(&token).await;
                }
            });
        }
        Ok("已退出登录".to_owned())
    }

    /// Binds this device to the currently logged-in account (NEVER calls
    /// `publish`, so `YQdeskService` `EndpointAddr` is never overwritten).
    pub fn bind_local(&self) -> Result<String, String> {
        let session = match load_logged_in_session(&self.data_dir) {
            Ok(s) => s,
            Err(e) => return self.set_error(e),
        };
        let guard = self.try_begin_busy("正在将本机绑定至当前账号…")?;

        let data_dir = self.data_dir.clone();
        let secret_key = self.secret_key.clone();
        let state = Arc::clone(&self.state);
        let controlled = Arc::clone(&self.controlled);
        let controlling_short_id = Arc::clone(&self.controlling_short_id);
        let lan_cache = Arc::clone(&self.lan_cache);

        self.runtime.spawn(async move {
            let _guard = guard;
            let settings = SettingsStore::open(&data_dir)
                .and_then(|s| s.load())
                .unwrap_or_default();
            let dir = match HttpDirectory::new(&session.server_url, &settings.registration_code) {
                Ok(d) => d.with_account_token(session.session_token.clone()),
                Err(err) => {
                    let msg = map_account_error(err, false, false);
                    state.update(|s| {
                        s.account.status_message = msg;
                        s.account.status_kind = "error".to_owned();
                    });
                    return;
                }
            };

            if let Err(err) = bind_local_device_inner(
                &data_dir,
                &secret_key,
                &dir,
                &session.session_token,
                &settings.registration_code,
                &state,
            )
            .await
            {
                state.update(|s| {
                    s.account.status_message = err;
                    s.account.status_kind = "error".to_owned();
                });
                return;
            }

            let mut updated = session.clone();
            updated.device_bound = true;
            if let Ok(store) = AccountSessionStore::open(&data_dir) {
                let _ = store.save(&updated);
            }

            if let Ok(rows) = dir.account_devices(&session.session_token).await {
                let local_pk = secret_key.public().to_string();
                let local_id = resolve_local_short_id(&data_dir, &state);
                apply_account_devices_and_peers_with_lan(
                    &data_dir,
                    &local_pk,
                    local_id.as_deref(),
                    rows,
                    &state,
                    &controlling_short_id,
                    Some(&lan_cache),
                );
            }
            controlled.reload_presence();
            state.update(|s| {
                s.account.this_device_bound = true;
                s.account.status_message = "已将本机绑定至当前账号".to_owned();
                s.account.status_kind = "ok".to_owned();
            });
        });

        Ok("正在绑定本机…".to_owned())
    }

    /// Unbinds this local device from the currently logged-in account and
    /// immediately revokes same-account passwordless peer trust.
    pub fn unbind_local(&self) -> Result<String, String> {
        let session = match load_logged_in_session(&self.data_dir) {
            Ok(s) => s,
            Err(e) => return self.set_error(e),
        };
        let guard = self.try_begin_busy("正在解除本机账号绑定…")?;

        let data_dir = self.data_dir.clone();
        let secret_key = self.secret_key.clone();
        let state = Arc::clone(&self.state);
        let controlled = Arc::clone(&self.controlled);
        let controlling_short_id = Arc::clone(&self.controlling_short_id);
        let lan_cache = Arc::clone(&self.lan_cache);

        self.runtime.spawn(async move {
            let _guard = guard;
            let dir = match HttpDirectory::new(&session.server_url, "") {
                Ok(d) => d.with_account_token(session.session_token.clone()),
                Err(err) => {
                    state.update(|s| {
                        s.account.status_message = map_account_error(err, false, false);
                        s.account.status_kind = "error".to_owned();
                    });
                    return;
                }
            };

            let local_pk = secret_key.public().to_string();
            let mut target_short_id = resolve_local_short_id(&data_dir, &state);
            if target_short_id.is_none()
                && let Ok(rows) = dir.account_devices(&session.session_token).await
            {
                target_short_id = rows
                    .into_iter()
                    .find(|r| r.public_key == local_pk)
                    .map(|r| r.short_id);
            }

            let Some(short_id) = target_short_id else {
                revoke_local_binding(&data_dir, &state);
                state.update(|s| {
                    s.account.status_message = "本机尚未绑定到当前账号".to_owned();
                    s.account.status_kind = "info".to_owned();
                });
                return;
            };

            match dir
                .account_unbind_device(&session.session_token, &short_id)
                .await
            {
                Ok(()) | Err(DirectoryError::Status(404)) => {
                    revoke_local_binding(&data_dir, &state);
                    if let Ok(rows) = dir.account_devices(&session.session_token).await {
                        apply_account_devices_and_peers_with_lan(
                            &data_dir,
                            &local_pk,
                            Some(&short_id),
                            rows,
                            &state,
                            &controlling_short_id,
                            Some(&lan_cache),
                        );
                    }
                    controlled.reload_presence();
                    state.update(|s| {
                        s.account.status_message = "已解除本机账号绑定".to_owned();
                        s.account.status_kind = "ok".to_owned();
                    });
                }
                Err(err) => {
                    state.update(|s| {
                        s.account.status_message = map_account_error(err, false, false);
                        s.account.status_kind = "error".to_owned();
                    });
                }
            }
        });

        Ok("正在解除本机绑定…".to_owned())
    }

    /// Removes any bound device (`id`) from the currently logged-in account.
    pub fn unbind_device(&self, id: String) -> Result<String, String> {
        let session = match load_logged_in_session(&self.data_dir) {
            Ok(s) => s,
            Err(e) => return self.set_error(e),
        };
        let target_id = normalize_short_id(&id);
        if target_id.is_empty() {
            return self.set_error("设备 ID 不能为空".to_owned());
        }
        let guard = self.try_begin_busy("正在从账号移除设备…")?;

        let data_dir = self.data_dir.clone();
        let secret_key = self.secret_key.clone();
        let state = Arc::clone(&self.state);
        let controlled = Arc::clone(&self.controlled);
        let controlling_short_id = Arc::clone(&self.controlling_short_id);
        let lan_cache = Arc::clone(&self.lan_cache);

        self.runtime.spawn(async move {
            let _guard = guard;
            let dir = match HttpDirectory::new(&session.server_url, "") {
                Ok(d) => d.with_account_token(session.session_token.clone()),
                Err(err) => {
                    state.update(|s| {
                        s.account.status_message = map_account_error(err, false, false);
                        s.account.status_kind = "error".to_owned();
                    });
                    return;
                }
            };

            if let Err(err) = dir
                .account_unbind_device(&session.session_token, &target_id)
                .await
            {
                state.update(|s| {
                    s.account.status_message = map_account_error(err, false, false);
                    s.account.status_kind = "error".to_owned();
                });
                return;
            }

            let local_id = resolve_local_short_id(&data_dir, &state);
            if local_id.as_deref() == Some(target_id.as_str()) {
                revoke_local_binding(&data_dir, &state);
            }

            if let Ok(rows) = dir.account_devices(&session.session_token).await {
                let local_pk = secret_key.public().to_string();
                apply_account_devices_and_peers_with_lan(
                    &data_dir,
                    &local_pk,
                    local_id.as_deref(),
                    rows,
                    &state,
                    &controlling_short_id,
                    Some(&lan_cache),
                );
            }
            controlled.reload_presence();
            state.update(|s| {
                s.account.status_message = "已从账号移除该设备".to_owned();
                s.account.status_kind = "ok".to_owned();
            });
        });

        Ok("正在移除设备…".to_owned())
    }

    /// Updates a bound device's cloud remark (`alias`). Empty string clears the
    /// remark back to the device's raw hostname.
    pub fn rename_device(&self, id: String, alias: String) -> Result<String, String> {
        let session = match load_logged_in_session(&self.data_dir) {
            Ok(s) => s,
            Err(e) => return self.set_error(e),
        };
        let target_id = normalize_short_id(&id);
        if target_id.is_empty() {
            return self.set_error("设备 ID 不能为空".to_owned());
        }
        let trimmed_alias = alias.trim().to_owned();
        if trimmed_alias.chars().count() > MAX_ALIAS_CHARS {
            return self.set_error(format!("设备备注不能超过 {MAX_ALIAS_CHARS} 个字符"));
        }
        let guard = self.try_begin_busy("正在更新设备备注…")?;

        let data_dir = self.data_dir.clone();
        let secret_key = self.secret_key.clone();
        let state = Arc::clone(&self.state);
        let controlling_short_id = Arc::clone(&self.controlling_short_id);
        let lan_cache = Arc::clone(&self.lan_cache);

        self.runtime.spawn(async move {
            let _guard = guard;
            let dir = match HttpDirectory::new(&session.server_url, "") {
                Ok(d) => d.with_account_token(session.session_token.clone()),
                Err(err) => {
                    state.update(|s| {
                        s.account.status_message = map_account_error(err, false, false);
                        s.account.status_kind = "error".to_owned();
                    });
                    return;
                }
            };

            let req = AccountDeviceMetaRequest {
                alias: Some(trimmed_alias),
                wol_mac: None,
                wol_broadcast: None,
            };
            if let Err(err) = dir
                .account_update_device_meta(&session.session_token, &target_id, &req)
                .await
            {
                state.update(|s| {
                    s.account.status_message = map_account_error(err, false, false);
                    s.account.status_kind = "error".to_owned();
                });
                return;
            }

            if let Ok(rows) = dir.account_devices(&session.session_token).await {
                let local_pk = secret_key.public().to_string();
                let local_id = resolve_local_short_id(&data_dir, &state);
                apply_account_devices_and_peers_with_lan(
                    &data_dir,
                    &local_pk,
                    local_id.as_deref(),
                    rows,
                    &state,
                    &controlling_short_id,
                    Some(&lan_cache),
                );
            }
            state.update(|s| {
                s.account.status_message = "设备备注已更新".to_owned();
                s.account.status_kind = "ok".to_owned();
            });
        });

        Ok("正在更新设备备注…".to_owned())
    }

    /// Best-effort cloud sync of WOL MAC / broadcast metadata after a local
    /// `wol_bind` or `wol_unbind` command succeeds while logged in.
    pub fn sync_wol_meta_best_effort(&self, id: String, wol_mac: String, wol_broadcast: String) {
        let Ok(session) = load_logged_in_session(&self.data_dir) else {
            return;
        };
        let target_id = normalize_short_id(&id);
        if target_id.is_empty() {
            return;
        }
        self.runtime.spawn(async move {
            let Ok(dir) = HttpDirectory::new(&session.server_url, "") else {
                return;
            };
            let req = AccountDeviceMetaRequest {
                alias: None,
                wol_mac: Some(wol_mac),
                wol_broadcast: Some(wol_broadcast),
            };
            let _ = dir
                .account_update_device_meta(&session.session_token, &target_id, &req)
                .await;
        });
    }
}

fn load_logged_in_session(data_dir: &Path) -> Result<AccountSessionFile, String> {
    let session = AccountSessionStore::open(data_dir)
        .and_then(|s| s.load())
        .map_err(|e| format!("读取账号状态失败：{e}"))?;
    if !session.is_logged_in() || session.server_url.trim().is_empty() {
        return Err("请先登录账号".to_owned());
    }
    Ok(session)
}

fn resolve_local_short_id(data_dir: &Path, state: &Arc<AppState>) -> Option<String> {
    let from_state = state.lock().device_id.trim().to_owned();
    if !from_state.is_empty() {
        return Some(from_state);
    }
    SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .ok()
        .and_then(|s| s.short_id)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn revoke_local_binding(data_dir: &Path, state: &Arc<AppState>) {
    if let Ok(store) = AccountSessionStore::open(data_dir)
        && let Ok(mut session) = store.load()
        && session.device_bound
    {
        session.device_bound = false;
        let _ = store.save(&session);
    }
    if let Ok(peers) = AccountPeersStore::open(data_dir) {
        let _ = peers.clear();
    }
    state.update(|s| {
        s.account.this_device_bound = false;
        s.account.peer_count = 0;
    });
    crate::service_ipc::sync_owner_account_from_user_dir(data_dir, &owner_sync_root(data_dir));
}

/// Ensures this device is registered on the directory server (ONLY `register`,
/// NEVER `publish` so `YQdeskService`'s `EndpointAddr` is never overwritten)
/// and binds its Ed25519 identity to the logged-in account.
async fn bind_local_device_inner(
    data_dir: &Path,
    secret_key: &SecretKey,
    auth_dir: &HttpDirectory,
    session_token: &str,
    registration_code: &str,
    state: &Arc<AppState>,
) -> Result<DeviceRow, String> {
    let settings = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let local_name = if settings.device_alias.trim().is_empty() {
        local_host_name()
    } else {
        settings.device_alias.trim().to_owned()
    };
    let desired_alias =
        (!settings.device_alias.trim().is_empty()).then(|| settings.device_alias.trim().to_owned());

    // Register first only when `short_id` is missing (or retry below if the
    // server does not yet know this public key). NEVER call `publish` here!
    let cached_id = resolve_local_short_id(data_dir, state);
    if cached_id.is_none() {
        let short_id = auth_dir
            .register(
                secret_key,
                &local_name,
                current_platform(),
                registration_code,
            )
            .await
            .map_err(|e| map_account_error(e, false, false))?;
        let _ = save_short_id(data_dir, &short_id);
        state.update(|s| {
            if s.device_id.is_empty() {
                s.device_id = short_id;
            }
        });
    }

    let req = AccountBindDeviceRequest {
        alias: desired_alias.clone(),
        wol_mac: None,
        wol_broadcast: None,
    };
    match auth_dir
        .account_bind_device(secret_key, session_token, &req)
        .await
    {
        Ok(row) => {
            let _ = save_short_id(data_dir, &row.short_id);
            state.update(|s| {
                if s.device_id.is_empty() {
                    s.device_id = row.short_id.clone();
                }
            });
            Ok(row)
        }
        Err(DirectoryError::Status(401)) => {
            // Device key may not exist on this server yet (e.g. switched serverUrl):
            // register once (still NEVER calling `publish`) and retry bind.
            let short_id = auth_dir
                .register(
                    secret_key,
                    &local_name,
                    current_platform(),
                    registration_code,
                )
                .await
                .map_err(|e| map_account_error(e, false, false))?;
            let _ = save_short_id(data_dir, &short_id);
            state.update(|s| s.device_id = short_id);
            auth_dir
                .account_bind_device(secret_key, session_token, &req)
                .await
                .map_err(|e| map_account_error(e, false, false))
        }
        Err(err) => Err(map_account_error(err, false, false)),
    }
}

/// Checks whether a normalized `account.server_url` matches `settings.server_url`.
fn urls_match(a: &str, b: &str) -> bool {
    let na = normalize_url(a);
    !na.is_empty() && na == normalize_url(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yq_core::auth::GraceTrust;
    use yq_core::protocol::permission;
    use yq_core::settings::TrustedDevices;

    use crate::auth_store::trusted_closure;

    #[test]
    fn trusted_closure_honors_same_account_peers_and_security_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let peer_a = SecretKey::generate().public();
        let stranger = SecretKey::generate().public();

        let settings_store = SettingsStore::open(dir.path()).unwrap();
        let mut s = settings_store.load().unwrap();
        s.server_url = "http://127.0.0.1:8710".into();
        settings_store.save(&s).unwrap();

        let acct_store = AccountSessionStore::open(dir.path()).unwrap();
        let valid_session = AccountSessionFile {
            server_url: "http://127.0.0.1:8710/".into(),
            username: "alice".into(),
            session_token: "tok-live".into(),
            expires_unix_ms: u64::MAX / 2,
            device_bound: true,
        };
        acct_store.save(&valid_session).unwrap();

        let peers_store = AccountPeersStore::open(dir.path()).unwrap();
        peers_store
            .save(&AccountPeersFile {
                server_url: "http://127.0.0.1:8710".into(),
                username: "alice".into(),
                this_device_bound: true,
                updated_unix_ms: 1_000,
                peer_endpoint_ids: vec![peer_a.to_string()],
            })
            .unwrap();

        let trusted = Arc::new(TrustedDevices::open(dir.path()).unwrap());
        let grace = Arc::new(GraceTrust::new());
        let closure = trusted_closure(dir.path().to_path_buf(), trusted, grace);

        // Default settings: auto_trust=true, require_password=false, dual=false -> CONTROL.
        assert_eq!(closure(&peer_a), Some(permission::CONTROL));
        assert_eq!(closure(&stranger), None);

        // Mismatched server_url in settings.json -> immediately blocks stale peers!
        s.server_url = "http://other-server.local:8710".into();
        settings_store.save(&s).unwrap();
        assert_eq!(closure(&peer_a), None);
        s.server_url = "http://127.0.0.1:8710".into();
        settings_store.save(&s).unwrap();
        assert_eq!(closure(&peer_a), Some(permission::CONTROL));

        // Logged-out account.json with leftover account_peers.json -> MUST reject!
        acct_store.clear().unwrap();
        assert_eq!(closure(&peer_a), None);
        let mut expired = valid_session.clone();
        expired.expires_unix_ms = 1;
        acct_store.save(&expired).unwrap();
        assert_eq!(closure(&peer_a), None);
        let mut unbound = valid_session.clone();
        unbound.device_bound = false;
        acct_store.save(&unbound).unwrap();
        assert_eq!(closure(&peer_a), None);
        acct_store.save(&valid_session).unwrap();
        assert_eq!(closure(&peer_a), Some(permission::CONTROL));

        // Single-machine require_password override -> blocks passwordless auto-trust.
        let mut s = settings_store.load().unwrap();
        s.account_require_password = true;
        settings_store.save(&s).unwrap();
        assert_eq!(closure(&peer_a), None);

        // Dual auth override -> blocks passwordless auto-trust.
        s.account_require_password = false;
        s.auth_dual = true;
        settings_store.save(&s).unwrap();
        assert_eq!(closure(&peer_a), None);

        // account_auto_trust=false -> blocks passwordless auto-trust.
        s.auth_dual = false;
        s.account_auto_trust = false;
        settings_store.save(&s).unwrap();
        assert_eq!(closure(&peer_a), None);

        // Re-enable -> admitted again, then clearing peers revokes immediately!
        s.account_auto_trust = true;
        settings_store.save(&s).unwrap();
        assert_eq!(closure(&peer_a), Some(permission::CONTROL));

        peers_store.clear().unwrap();
        assert_eq!(closure(&peer_a), None);
    }

    #[test]
    fn apply_account_devices_updates_peers_cloud_wol_and_revokes_on_remote_unbind() {
        let dir = tempfile::tempdir().unwrap();
        let local_key = SecretKey::generate();
        let peer_key = SecretKey::generate();
        let local_pk = local_key.public().to_string();
        let peer_pk = peer_key.public().to_string();

        let state = Arc::new(AppState::default());
        let controlling = Arc::new(Mutex::new(None));

        let settings_store = SettingsStore::open(dir.path()).unwrap();
        let mut s = settings_store.load().unwrap();
        s.server_url = "http://127.0.0.1:8710".into();
        settings_store.save(&s).unwrap();

        AccountSessionStore::open(dir.path())
            .unwrap()
            .save(&AccountSessionFile {
                server_url: "http://127.0.0.1:8710".into(),
                username: "alice".into(),
                session_token: "tok".into(),
                expires_unix_ms: u64::MAX / 2,
                device_bound: true,
            })
            .unwrap();

        let rows = vec![
            DeviceRow {
                short_id: "111222333".into(),
                name: "LocalPC".into(),
                online: true,
                platform: "windows".into(),
                public_key: local_pk.clone(),
                alias: String::new(),
                hostname: "LocalPC".into(),
                wol_mac: String::new(),
                wol_broadcast: String::new(),
                last_seen_unix_ms: Some(10_000),
                account_bound: true,
            },
            DeviceRow {
                short_id: "444555666".into(),
                name: "Studio Mac".into(),
                online: false,
                platform: "macos".into(),
                public_key: peer_pk.clone(),
                alias: "Studio Mac".into(),
                hostname: "MacBookPro".into(),
                wol_mac: "AA:BB:CC:DD:EE:01".into(),
                wol_broadcast: "192.168.1.255".into(),
                last_seen_unix_ms: Some(9_500),
                account_bound: true,
            },
        ];

        apply_account_devices_and_peers(
            dir.path(),
            &local_pk,
            Some("111222333"),
            rows,
            &state,
            &controlling,
        );

        let snap = state.snapshot();
        assert!(snap.account.this_device_bound);
        assert_eq!(snap.account.peer_count, 1);
        // Account view must include ALL bound devices (both local self + offline peer).
        assert_eq!(snap.devices.len(), 2);
        assert_eq!(snap.devices[0].id, "111222333");
        assert!(snap.devices[0].online);
        assert_eq!(snap.devices[1].id, "444555666");
        assert!(!snap.devices[1].online);
        assert_eq!(snap.devices[1].name, "Studio Mac");
        assert_eq!(snap.devices[1].alias, "Studio Mac");
        assert_eq!(snap.devices[1].hostname, "MacBookPro");
        assert_eq!(snap.devices[1].platform, "macos");
        assert!(snap.devices[1].account_bound);
        assert_eq!(snap.devices[1].last_seen_unix_ms, 9_500);
        assert_eq!(snap.devices[1].mac, "AA:BB:CC:DD:EE:01");
        assert!(is_same_account_trusted_peer(dir.path(), &peer_key.public()));

        // Remote unbind detected on next heartbeat -> clears peers immediately.
        let unbound_rows = vec![DeviceRow {
            short_id: "111222333".into(),
            name: "LocalPC".into(),
            online: true,
            platform: "windows".into(),
            public_key: local_pk.clone(),
            alias: String::new(),
            hostname: "LocalPC".into(),
            wol_mac: String::new(),
            wol_broadcast: String::new(),
            last_seen_unix_ms: Some(12_000),
            account_bound: false,
        }];
        apply_account_devices_and_peers(
            dir.path(),
            &local_pk,
            Some("111222333"),
            unbound_rows,
            &state,
            &controlling,
        );
        assert!(!state.snapshot().account.this_device_bound);
        assert_eq!(state.snapshot().account.peer_count, 0);
        assert!(!is_same_account_trusted_peer(
            dir.path(),
            &peer_key.public()
        ));
        assert!(
            !AccountSessionStore::open(dir.path())
                .unwrap()
                .load()
                .unwrap()
                .device_bound
        );
        assert!(urls_match(
            "http://127.0.0.1:8710/",
            "http://127.0.0.1:8710"
        ));
    }

    #[test]
    fn same_account_cache_miss_refreshes_peers_on_demand_and_grants_control() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let srv_dir = tempfile::tempdir().unwrap();
        let local_dir = tempfile::tempdir().unwrap();
        let local_key = SecretKey::generate();
        let peer_key = SecretKey::generate();
        let stranger_key = SecretKey::generate();

        let (base_url, token, local_sid) = rt.block_on(async {
            let (srv, _) = yq_server::run_api(yq_server::ServerOpts {
                http_bind: "127.0.0.1:0".parse().unwrap(),
                db_path: srv_dir.path().join("acct_on_demand.sqlite"),
                registration_code: Some("reg-od".to_owned()),
                relay: None,
                trust_proxy: false,
            })
            .await
            .unwrap();
            let url = format!("http://{}", srv.http_addr);
            let dir = HttpDirectory::new(&url, "reg-od").unwrap();
            let auth = dir
                .account_register("nightcat", "CorrectHorse99!", "reg-od")
                .await
                .unwrap();
            let authed = dir.with_account_token(auth.session_token.clone());

            let sid_a = authed
                .register(&local_key, "YQ-NB", "windows", "reg-od")
                .await
                .unwrap();
            authed
                .account_bind_device(
                    &local_key,
                    &auth.session_token,
                    &AccountBindDeviceRequest {
                        alias: Some("YQ-NB".into()),
                        wol_mac: None,
                        wol_broadcast: None,
                    },
                )
                .await
                .unwrap();

            let _sid_b = authed
                .register(&peer_key, "YQ-AMD", "windows", "reg-od")
                .await
                .unwrap();
            authed
                .account_bind_device(
                    &peer_key,
                    &auth.session_token,
                    &AccountBindDeviceRequest {
                        alias: Some("YQ-AMD".into()),
                        wol_mac: None,
                        wol_broadcast: None,
                    },
                )
                .await
                .unwrap();

            // Keep `srv` alive on the runtime by leaking its handle inside this test scope.
            std::mem::forget(srv);
            (url, auth.session_token, sid_a)
        });

        let settings_store = SettingsStore::open(local_dir.path()).unwrap();
        let mut s = settings_store.load().unwrap();
        s.server_url = base_url.clone();
        s.registration_code = "reg-od".to_owned();
        s.short_id = Some(local_sid);
        settings_store.save(&s).unwrap();

        AccountSessionStore::open(local_dir.path())
            .unwrap()
            .save(&AccountSessionFile {
                server_url: base_url,
                username: "nightcat".to_owned(),
                session_token: token,
                expires_unix_ms: u64::MAX / 2,
                device_bound: true,
            })
            .unwrap();

        // Intentionally leave `account_peers.json` EMPTY to simulate `YQ-AMD`
        // dialing `YQ-NB` right after binding before the 30s presence poll!
        let trusted = Arc::new(TrustedDevices::open(local_dir.path()).unwrap());
        let grace = Arc::new(GraceTrust::new());
        let closure = trusted_closure(local_dir.path().to_path_buf(), trusted, grace);

        assert_eq!(
            closure(&peer_key.public()),
            Some(permission::CONTROL),
            "cache miss on bound same-account peer must refresh on demand and grant CONTROL"
        );
        assert_eq!(closure(&stranger_key.public()), None);

        let access = |local: &SecretKey, peer: &SecretKey, confirm| {
            rt.block_on(verified_account_access(
                local_dir.path(),
                local.public(),
                peer.public(),
                confirm,
            ))
        };
        s.auth_dual = true;
        settings_store.save(&s).unwrap();
        assert_eq!(closure(&peer_key.public()), None);
        assert_eq!(
            access(&local_key, &peer_key, true),
            Some(AccountAccess::Confirm)
        );
        assert_eq!(access(&local_key, &peer_key, false), None);
        assert_eq!(access(&stranger_key, &peer_key, true), None);
        assert_eq!(access(&local_key, &stranger_key, true), None);
        s.account_prompt_only = Some(false);
        settings_store.save(&s).unwrap();
        assert_eq!(
            access(&local_key, &peer_key, false),
            Some(AccountAccess::Direct)
        );
        s.auth_dual = false;
        s.account_prompt_only = Some(true);
        settings_store.save(&s).unwrap();
        assert_eq!(closure(&peer_key.public()), None);
        assert_eq!(
            access(&local_key, &peer_key, true),
            Some(AccountAccess::Confirm)
        );
        s.account_require_password = true;
        settings_store.save(&s).unwrap();
        assert_eq!(access(&local_key, &peer_key, true), None);
        s.account_require_password = false;
        s.account_auto_trust = false;
        settings_store.save(&s).unwrap();
        assert_eq!(access(&local_key, &peer_key, true), None);
    }
}
