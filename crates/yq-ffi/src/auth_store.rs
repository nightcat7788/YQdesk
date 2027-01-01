//! Persistence, settings read-modify-write, authorization verifier, and node
//! key helpers shared across the FFI runtime, controlled host, and controller
//! host.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use iroh::{EndpointId, SecretKey};
use yq_core::auth::{
    AuthError, FIXED_PASSWORD_MIN_LEN, GraceTrust, PasswordRecord, RateLimiterState, verify_proof,
};
use yq_core::directory::HttpDirectory;
use yq_core::overlay::SavedOverlayPos;
use yq_core::protocol::permission;
use yq_core::settings::{
    AccountPeersStore, AccountSessionStore, AuthStateFile, CodeRefresh, MAX_RECENT_DEVICES,
    PasswordStoreFile, RecentDevice, SettingsError, SettingsFile, SettingsStore, TrustedDevices,
    WolBinding,
};
use yq_core::transport::controlled::{PasswordAttemptError, PasswordVerifier};
use yq_core::transport::controller::PasswordInput;
use yq_core::transport::keys::{NodeKey, load_or_create};

use crate::state::{
    AccountSnapshot, RecentDeviceSnapshot, TrustedDeviceSnapshot, group_thin_id, unix_ms_now,
};

#[cfg(windows)]
use yq_platform_windows::dpapi::DpapiFileStore;

/// Unambiguous 31-character alphabet (no 0/O, 1/I/L) used for both temporary
/// verification codes (8 chars) and generated access passwords (16 chars).
pub const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

pub const TEMP_CODE_LEN: usize = 8;
pub const GENERATED_PASSWORD_LEN: usize = 16;

pub const PASSWORD_TOO_SHORT_HINT: &str = "至少 12 个字符：短密码会在冒充的机器上被离线猜出来";
pub const REGISTRATION_REFUSED_HINT: &str = "服务器拒绝了注册：检查服务器地址与注册码";
pub const NO_SERVER_HINT: &str =
    "还没有配置服务器：在 设置 › 网络 填入服务器地址与注册码，这里会列出你的设备。";

/// Built-in official HTTPS directory & WebCodecs portal URL pre-configured out
/// of the box so end users never need to type a server address manually.
pub const BUILTIN_SERVER_URL: &str = "https://desktop.homedns.net";

/// Built-in registration code paired with [`BUILTIN_SERVER_URL`].
pub const BUILTIN_REGISTRATION_CODE: &str = "yq-UqqHhkYq4bbpQGjmjikEtGsn";

const LEGACY_BUILTIN_URLS: &[&str] = &[
    "http://107.172.127.175:8710",
    "https://107.172.127.175:8710",
    "http://desktop.homedns.net",
];

/// Returns `true` when `url` points to the built-in official `desktop.homedns.net` server.
pub fn is_builtin_server_url(url: &str) -> bool {
    let norm = url.trim().trim_end_matches('/');
    norm.eq_ignore_ascii_case(BUILTIN_SERVER_URL)
        || norm.eq_ignore_ascii_case("http://desktop.homedns.net")
}

fn is_legacy_builtin_url(url: &str) -> bool {
    let norm = url.trim().trim_end_matches('/');
    LEGACY_BUILTIN_URLS
        .iter()
        .any(|legacy| norm.eq_ignore_ascii_case(legacy))
}

/// Resolves the registration code to send for `server_url`, automatically
/// supplying [`BUILTIN_REGISTRATION_CODE`] when using [`BUILTIN_SERVER_URL`]
/// with an empty user registration code field.
pub fn effective_registration_code(server_url: &str, reg_code: &str) -> String {
    let trimmed = reg_code.trim();
    if !trimmed.is_empty() {
        trimmed.to_owned()
    } else if is_builtin_server_url(server_url) {
        BUILTIN_REGISTRATION_CODE.to_owned()
    } else {
        String::new()
    }
}

/// Loads `settings.json` from `data_dir`, automatically seeding
/// [`BUILTIN_SERVER_URL`] + [`BUILTIN_REGISTRATION_CODE`] on first launch (when
/// `settings.json` does not exist yet) and seamlessly migrating legacy raw-IP
/// `http://107.172.127.175:8710` installations (including `account.json` and
/// `account_peers.json`) to `https://desktop.homedns.net`.
pub(crate) fn load_startup_settings(data_dir: &Path) -> (SettingsFile, AccountSnapshot) {
    let _guard = lock_settings_rmw();
    let settings_exists = data_dir.join("settings.json").exists();
    let Ok(store) = SettingsStore::open(data_dir) else {
        let settings = SettingsFile {
            server_url: BUILTIN_SERVER_URL.to_owned(),
            registration_code: BUILTIN_REGISTRATION_CODE.to_owned(),
            ..SettingsFile::default()
        };
        return (settings, AccountSnapshot::default());
    };
    let mut settings = store.load().unwrap_or_default();
    let mut changed = false;

    if !settings_exists {
        settings.server_url = BUILTIN_SERVER_URL.to_owned();
        settings.registration_code = BUILTIN_REGISTRATION_CODE.to_owned();
        changed = true;
    } else if is_legacy_builtin_url(&settings.server_url) {
        settings.server_url = BUILTIN_SERVER_URL.to_owned();
        if settings.registration_code.trim().is_empty() {
            settings.registration_code = BUILTIN_REGISTRATION_CODE.to_owned();
        }
        changed = true;
    } else if is_builtin_server_url(&settings.server_url)
        && settings.registration_code.trim().is_empty()
    {
        settings.registration_code = BUILTIN_REGISTRATION_CODE.to_owned();
        changed = true;
    }

    if changed {
        let _ = store.save(&settings);
    }

    // Migrate any persisted account session / trusted peers from legacy raw IP
    // to `https://desktop.homedns.net` so logged-in accounts keep working seamlessly.
    let session = AccountSessionStore::open(data_dir)
        .and_then(|store| {
            let mut session = store.load()?;
            if is_legacy_builtin_url(&session.server_url) {
                session.server_url = BUILTIN_SERVER_URL.to_owned();
                let _ = store.save(&session);
            }
            Ok(session)
        })
        .unwrap_or_default();
    let peers = AccountPeersStore::open(data_dir)
        .and_then(|store| {
            let mut peers = store.load()?;
            if is_legacy_builtin_url(&peers.server_url) {
                peers.server_url = BUILTIN_SERVER_URL.to_owned();
                let _ = store.save(&peers);
            }
            Ok(peers)
        })
        .unwrap_or_default();
    // The migration has already read all three files. Keep just the
    // projection required for the first UI snapshot, never authorization.
    let mut account = AccountSnapshot::default();
    crate::account_host::project_account(&mut account, &settings, session, peers);
    (settings, account)
}

static SETTINGS_RMW_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock_settings_rmw() -> MutexGuard<'static, ()> {
    SETTINGS_RMW_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecuritySettings {
    pub code: bool,
    pub prompt: bool,
    pub dual: bool,
    pub refresh: CodeRefresh,
    pub allow_terminal: bool,
    pub account_auto_trust: bool,
    pub account_require_password: bool,
    pub account_prompt_only: bool,
}

/// In-memory controlled-side authorization state: temporary verification code
/// (plaintext + Argon2id record), rate-limiter state, local node id, and
/// rotation timestamp.
pub struct FfiAuthState {
    pub temp: RwLock<PasswordRecord>,
    pub temp_code: RwLock<PasswordInput>,
    pub limiter: Mutex<RateLimiterState>,
    pub controlled: EndpointId,
    pub rotation_unix_ms: AtomicU64,
}

impl FfiAuthState {
    pub fn new(
        temp: PasswordRecord,
        temp_code: PasswordInput,
        limiter: RateLimiterState,
        controlled: EndpointId,
        now_unix_ms: u64,
    ) -> Self {
        Self {
            temp: RwLock::new(temp),
            temp_code: RwLock::new(temp_code),
            limiter: Mutex::new(limiter),
            controlled,
            rotation_unix_ms: AtomicU64::new(now_unix_ms),
        }
    }

    pub fn current_code(&self) -> String {
        read_lock(&self.temp_code).expose().to_owned()
    }
}

fn read_lock<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write_lock<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

fn limiter_lock(limiter: &Mutex<RateLimiterState>) -> MutexGuard<'_, RateLimiterState> {
    limiter.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Rejection-sampled random string over [`CODE_ALPHABET`].
pub fn random_code(len: usize) -> Result<String, String> {
    let top = 256 - 256 % CODE_ALPHABET.len();
    let mut code = String::with_capacity(len);
    let mut byte = [0u8; 1];
    while code.chars().count() < len {
        getrandom::getrandom(&mut byte).map_err(|e| format!("生成随机码失败：{e}"))?;
        if (byte[0] as usize) < top {
            code.push(CODE_ALPHABET[byte[0] as usize % CODE_ALPHABET.len()] as char);
        }
    }
    Ok(code)
}

pub fn generate_temp_code() -> Result<(PasswordInput, PasswordRecord), String> {
    let code = random_code(TEMP_CODE_LEN)?;
    let record = PasswordRecord::new(&code).map_err(|e| format!("生成临时验证码记录失败：{e}"))?;
    Ok((PasswordInput::new(code), record))
}

pub fn generate_fixed_password() -> Result<String, String> {
    random_code(GENERATED_PASSWORD_LEN)
}

pub fn rotate_temp_code(
    state: &FfiAuthState,
    policy: CodeRefresh,
    now_unix_ms: u64,
) -> Result<(), String> {
    const DAY_MS: u64 = 86_400_000;
    match policy {
        CodeRefresh::Never => Ok(()),
        CodeRefresh::Daily
            if now_unix_ms / DAY_MS == state.rotation_unix_ms.load(Ordering::Relaxed) / DAY_MS =>
        {
            Ok(())
        }
        _ => {
            let (code, record) = generate_temp_code()?;
            let mut temp = write_lock(&state.temp);
            let mut plaintext = write_lock(&state.temp_code);
            *temp = record;
            *plaintext = code;
            drop(temp);
            drop(plaintext);
            state.rotation_unix_ms.store(now_unix_ms, Ordering::Relaxed);
            Ok(())
        }
    }
}

#[cfg(test)]
#[allow(clippy::type_complexity)]
pub fn trusted_closure(
    data_dir: PathBuf,
    trusted: Arc<TrustedDevices>,
    grace: Arc<GraceTrust>,
) -> Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync> {
    trusted_closure_with_local(data_dir, None, trusted, grace)
}

#[allow(clippy::type_complexity)]
pub fn trusted_closure_with_local(
    data_dir: PathBuf,
    local_id: Option<EndpointId>,
    trusted: Arc<TrustedDevices>,
    grace: Arc<GraceTrust>,
) -> Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync> {
    Arc::new(move |remote| {
        match trusted.permission_of(remote) {
            Ok(Some(perm)) => return Some(perm),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(error = %error, "可信名单读取失败，按不在名单处理");
            }
        }
        if let Some(perm) = grace.granted(remote) {
            return Some(perm);
        }
        if crate::account_host::is_same_account_trusted_peer_with_local(
            &data_dir,
            local_id.as_ref(),
            remote,
        ) {
            return Some(permission::CONTROL);
        }
        None
    })
}

pub fn password_verifier(
    state: Arc<FfiAuthState>,
    fixed: Option<PasswordRecord>,
    store_dir: PathBuf,
    prompt_after_proof: bool,
) -> Arc<dyn PasswordVerifier> {
    Arc::new(AssembledVerifier {
        state,
        fixed,
        store_dir,
        prompt_after_proof,
        challenge_index: AtomicUsize::new(0),
    })
}

struct AssembledVerifier {
    state: Arc<FfiAuthState>,
    fixed: Option<PasswordRecord>,
    store_dir: PathBuf,
    prompt_after_proof: bool,
    challenge_index: AtomicUsize,
}

fn remote_key(remote: &EndpointId) -> Option<String> {
    serde_json::to_string(remote).ok()
}

impl PasswordVerifier for AssembledVerifier {
    fn challenge_salt(&self) -> Option<[u8; 16]> {
        let index = self.challenge_index.fetch_add(1, Ordering::Relaxed);
        match (index % 2 == 1, self.fixed.as_ref()) {
            (true, Some(fixed)) => Some(fixed.salt),
            _ => Some(read_lock(&self.state.temp).salt),
        }
    }

    fn locked(&self, remote: &EndpointId) -> Option<u64> {
        let key = remote_key(remote)?;
        let limiter = limiter_lock(&self.state.limiter);
        limiter.check(&key, unix_ms_now()).err()
    }

    fn prompt_after_proof(&self) -> bool {
        self.prompt_after_proof
    }

    fn verify(
        &self,
        remote: &EndpointId,
        server_nonce: &[u8; 32],
        client_nonce: &[u8; 16],
        proof: &[u8; 32],
    ) -> Result<(), PasswordAttemptError> {
        let key = remote_key(remote)
            .ok_or_else(|| PasswordAttemptError::Internal("对端身份序列化失败".into()))?;
        let mut matched = {
            let temp = read_lock(&self.state.temp);
            verify_proof(
                &temp.hash,
                &temp.salt,
                server_nonce,
                client_nonce,
                remote,
                &self.state.controlled,
                proof,
            )
        };
        if !matched && let Some(fixed) = self.fixed.as_ref() {
            matched = verify_proof(
                &fixed.hash,
                &fixed.salt,
                server_nonce,
                client_nonce,
                remote,
                &self.state.controlled,
                proof,
            );
        }

        let mut limiter = limiter_lock(&self.state.limiter);
        if let Err(remaining) = limiter.check(&key, unix_ms_now()) {
            return Err(PasswordAttemptError::Locked(remaining));
        }
        let triggered = if matched {
            limiter.record_success(&key, unix_ms_now());
            0
        } else {
            limiter.record_failure(&key, unix_ms_now())
        };
        let config = limiter.config();
        let snapshot = limiter.snapshot();
        drop(limiter);
        if let Err(error) =
            AuthStateFile::open(&self.store_dir).and_then(|f| f.save_with_config(&snapshot, config))
        {
            tracing::warn!(error = %error, "限流快照没有写进 auth_state.json");
        }
        if matched {
            Ok(())
        } else if triggered > 0 {
            Err(PasswordAttemptError::Locked(triggered))
        } else {
            Err(PasswordAttemptError::Wrong)
        }
    }
}

/// Loads or creates the persistent node key in `data_dir/node.key`.
/// Uses DPAPI protection on Windows and a file-backed store on non-Windows.
pub fn load_or_create_node_key(data_dir: &Path) -> Result<NodeKey, String> {
    let key_path = data_dir.join("node.key");
    #[cfg(windows)]
    {
        let store = DpapiFileStore::new(key_path);
        load_or_create(&store).map_err(|e| format!("节点密钥：{e}"))
    }
    #[cfg(not(windows))]
    {
        let store = PlainFileSecretStore { path: key_path };
        load_or_create(&store).map_err(|e| format!("节点密钥：{e}"))
    }
}

/// Loads or creates the persistent node key in `data_dir/node.key` using
/// machine-scoped DPAPI (`CRYPTPROTECT_LOCAL_MACHINE`) on Windows so the
/// `LocalSystem` unattended service can unwrap it inside its ACL-protected
/// `private\` directory.
pub fn load_or_create_machine_node_key(data_dir: &Path) -> Result<NodeKey, String> {
    let key_path = data_dir.join("node.key");
    #[cfg(windows)]
    {
        let store = DpapiFileStore::new_machine(key_path);
        load_or_create(&store).map_err(|e| format!("服务节点密钥：{e}"))
    }
    #[cfg(not(windows))]
    {
        let store = PlainFileSecretStore { path: key_path };
        load_or_create(&store).map_err(|e| format!("服务节点密钥：{e}"))
    }
}

/// Returns `true` when a fixed unattended access password is configured.
pub fn has_fixed_password(data_dir: &Path) -> bool {
    PasswordStoreFile::open(data_dir)
        .and_then(|s| s.load())
        .ok()
        .and_then(|p| p.fixed)
        .is_some()
}

#[cfg(not(windows))]
struct PlainFileSecretStore {
    path: PathBuf,
}

#[cfg(not(windows))]
impl yq_core::transport::keys::SecretStore for PlainFileSecretStore {
    fn load(&self) -> Result<Option<SecretKey>, yq_core::transport::keys::KeyStoreError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let raw: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
                    yq_core::transport::keys::KeyStoreError("invalid node key length".into())
                })?;
                Ok(Some(SecretKey::from_bytes(&raw)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(yq_core::transport::keys::KeyStoreError(e.to_string())),
        }
    }

    fn discard(&self) -> Result<(), yq_core::transport::keys::KeyStoreError> {
        if !self.path.exists() {
            return Ok(());
        }
        let aside = self
            .path
            .with_file_name(format!("node.key.unreadable-{}", unix_ms_now()));
        std::fs::rename(&self.path, aside)
            .map_err(|e| yq_core::transport::keys::KeyStoreError(e.to_string()))
    }

    fn save(&self, key: &SecretKey) -> Result<(), yq_core::transport::keys::KeyStoreError> {
        yq_core::settings::write_replaced(&self.path, &key.to_bytes())
            .map_err(|e| yq_core::transport::keys::KeyStoreError(e.to_string()))
    }
}

pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("YQDESK_DATA_DIR") {
        let trimmed = dir.to_string_lossy().trim().to_owned();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(windows)]
    {
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(base).join("YQdesk");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("YQdesk");
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("yqdesk-data")
}

pub fn load_security(data_dir: &Path) -> SecuritySettings {
    let file = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    security_from_settings(data_dir, &file)
}

/// Startup has already loaded the migrated settings. Password rotation
/// remains a separate store and is always read from disk.
pub(crate) fn security_from_settings(data_dir: &Path, file: &SettingsFile) -> SecuritySettings {
    let refresh = PasswordStoreFile::open(data_dir)
        .and_then(|s| s.load())
        .ok()
        .and_then(|p| p.refresh)
        .unwrap_or_default();
    SecuritySettings {
        code: file.auth_code,
        prompt: file.auth_prompt,
        dual: file.auth_dual,
        refresh,
        allow_terminal: file.allow_terminal,
        account_auto_trust: file.account_auto_trust,
        account_require_password: file.account_require_password,
        account_prompt_only: file.account_prompt_only.unwrap_or(file.auth_dual),
    }
}

pub fn save_security(data_dir: &Path, s: &SecuritySettings) -> Result<(), String> {
    let _guard = lock_settings_rmw();
    let settings = SettingsStore::open(data_dir).map_err(|e| format!("设置存储：{e}"))?;
    let mut loaded = settings.load().map_err(|e| format!("设置存储：{e}"))?;
    loaded.auth_code = s.code;
    loaded.auth_prompt = s.prompt || s.dual;
    loaded.auth_dual = s.dual;
    loaded.allow_terminal = s.allow_terminal;
    loaded.account_auto_trust = s.account_auto_trust;
    loaded.account_require_password = s.account_require_password;
    loaded.account_prompt_only = Some(s.account_prompt_only);
    settings
        .save(&loaded)
        .map_err(|e| format!("设置存储：{e}"))?;

    let passwords = PasswordStoreFile::open(data_dir).map_err(|e| format!("访问密码存储：{e}"))?;
    let mut file = passwords.load().map_err(|e| format!("访问密码存储：{e}"))?;
    file.refresh = Some(s.refresh.clone());
    passwords
        .save(&file)
        .map_err(|e| format!("访问密码存储：{e}"))?;
    Ok(())
}

pub fn save_alias(data_dir: &Path, alias: &str) -> Result<String, SettingsError> {
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir)?;
    let mut loaded = store.load()?;
    loaded.device_alias = alias.trim().to_owned();
    store.save(&loaded)?;
    Ok(loaded.device_alias)
}

pub fn save_network(
    data_dir: &Path,
    server_url: &str,
    registration_code: &str,
) -> Result<(), String> {
    let trimmed = server_url.trim();
    if !trimmed.is_empty()
        && ((!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
            || HttpDirectory::new(trimmed, registration_code).is_err())
    {
        return Err(
            "服务器地址格式无效：请填写 http:// 或 https:// 开头的完整地址（例如 https://desktop.homedns.net）"
                .to_owned(),
        );
    }
    let final_url = if is_legacy_builtin_url(trimmed) {
        BUILTIN_SERVER_URL
    } else {
        trimmed
    };
    let final_code = if final_url.is_empty() {
        registration_code.trim().to_owned()
    } else {
        effective_registration_code(final_url, registration_code)
    };
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir).map_err(|e| format!("设置存储：{e}"))?;
    let mut loaded = store.load().map_err(|e| format!("设置存储：{e}"))?;
    loaded.server_url = final_url.to_owned();
    loaded.registration_code = final_code;
    store.save(&loaded).map_err(|e| format!("设置存储：{e}"))?;
    Ok(())
}

pub fn save_lan_discovery(data_dir: &Path, enabled: bool) -> Result<(), SettingsError> {
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir)?;
    let mut loaded = store.load()?;
    loaded.lan_discovery = enabled;
    store.save(&loaded)
}

pub fn save_direct_physical_nic(data_dir: &Path, enabled: bool) -> Result<(), SettingsError> {
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir)?;
    let mut loaded = store.load()?;
    loaded.direct_physical_nic = enabled;
    store.save(&loaded)
}

pub fn save_network_route_mode(data_dir: &Path, mode: &str) -> Result<String, SettingsError> {
    let normalized = yq_core::settings::normalize_network_route_mode(mode).to_owned();
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir)?;
    let mut loaded = store.load()?;
    loaded.network_route_mode = normalized.clone();
    store.save(&loaded)?;
    Ok(normalized)
}

pub(crate) fn save_allow_remote(data_dir: &Path, allow: Option<bool>) -> Result<(), SettingsError> {
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir)?;
    let mut loaded = store.load()?;
    loaded.allow_remote = allow;
    store.save(&loaded)
}

pub fn save_overlay_show(data_dir: &Path, show: bool) -> Result<(), SettingsError> {
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir)?;
    let mut loaded = store.load()?;
    loaded.overlay_show = show;
    store.save(&loaded)
}

pub fn save_overlay_pos(data_dir: &Path, pos: SavedOverlayPos) -> Result<(), SettingsError> {
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir)?;
    let mut loaded = store.load()?;
    loaded.overlay_pos = Some(pos);
    store.save(&loaded)
}

pub fn save_short_id(data_dir: &Path, short_id: &str) -> Result<(), SettingsError> {
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir)?;
    let mut loaded = store.load()?;
    loaded.short_id = Some(short_id.to_owned());
    store.save(&loaded)
}

pub fn save_wol_binding(
    data_dir: &Path,
    id: &str,
    binding: WolBinding,
) -> Result<SettingsFile, String> {
    let _guard = lock_settings_rmw();
    SettingsStore::open(data_dir)
        .and_then(|s| s.upsert_wol_binding(id, binding))
        .map_err(|e| format!("保存 WOL 绑定失败：{e}"))
}

pub fn remove_wol_binding(data_dir: &Path, id: &str) -> Result<SettingsFile, String> {
    let _guard = lock_settings_rmw();
    SettingsStore::open(data_dir)
        .and_then(|s| s.remove_wol_binding(id))
        .map_err(|e| format!("删除 WOL 绑定失败：{e}"))
}

pub fn set_fixed_password(data_dir: &Path, password: &str, confirm: &str) -> Result<(), String> {
    if password.is_empty() {
        return Err("先输入新密码".to_owned());
    }
    if password != confirm {
        return Err("两遍输入不一致".to_owned());
    }
    if password.chars().count() < FIXED_PASSWORD_MIN_LEN {
        return Err(PASSWORD_TOO_SHORT_HINT.to_owned());
    }
    let record = PasswordRecord::new_fixed(password).map_err(|e| match e {
        AuthError::TooShort => PASSWORD_TOO_SHORT_HINT.to_owned(),
        other => format!("访问密码没有更新：{other}"),
    })?;
    let _guard = lock_settings_rmw();
    let store = PasswordStoreFile::open(data_dir).map_err(|e| format!("访问密码存储：{e}"))?;
    let mut file = store.load().map_err(|e| format!("访问密码存储：{e}"))?;
    file.fixed = Some(record);
    store
        .save(&file)
        .map_err(|e| format!("访问密码存储：{e}"))?;
    Ok(())
}

pub fn trust_current(
    data_dir: &Path,
    remote: &EndpointId,
    perm: u8,
    name: &str,
) -> Result<(), String> {
    TrustedDevices::open(data_dir)
        .map_err(|e| format!("可信设备名单：{e}"))?
        .grant(remote, perm, name)
        .map_err(|e| format!("可信设备名单：{e}"))
}

pub fn untrust(data_dir: &Path, key: &str) -> Result<(), String> {
    TrustedDevices::open(data_dir)
        .map_err(|e| format!("可信设备名单：{e}"))?
        .revoke(key)
        .map_err(|e| format!("可信设备名单：{e}"))
}

pub fn list_trusted_devices(data_dir: &Path) -> Vec<TrustedDeviceSnapshot> {
    match TrustedDevices::open(data_dir).and_then(|t| t.list()) {
        Ok(rows) => rows
            .into_iter()
            .map(|(key, entry)| TrustedDeviceSnapshot {
                key,
                name: entry.name,
                permission: if entry.permission == permission::CONTROL {
                    "可控制".to_owned()
                } else {
                    "只读".to_owned()
                },
            })
            .collect(),
        Err(error) => {
            tracing::warn!(error = %error, "可信名单读取失败，列表按空显示");
            Vec::new()
        }
    }
}

pub fn recent_device_snapshots(settings: &SettingsFile) -> Vec<RecentDeviceSnapshot> {
    settings
        .recent_devices
        .iter()
        .take(MAX_RECENT_DEVICES)
        .map(|entry| {
            let display_id = group_thin_id(&entry.id);
            let name = if entry.name.trim().is_empty() {
                display_id.clone()
            } else {
                entry.name.clone()
            };
            let (mac, broadcast) = settings
                .wol_bindings
                .get(&entry.id)
                .map(|b| (b.mac.clone(), b.broadcast.clone()))
                .unwrap_or_default();
            RecentDeviceSnapshot {
                id: entry.id.clone(),
                display_id,
                name,
                platform: entry.platform.clone(),
                online: false,
                mac,
                broadcast,
            }
        })
        .collect()
}

pub fn record_recent_device(
    data_dir: &Path,
    id: String,
    name: String,
    platform: String,
    now_ms: u64,
) -> Option<Vec<RecentDeviceSnapshot>> {
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir).ok()?;
    let mut file = match store.load() {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(error = %error, "settings.json 损坏，跳过最近连接写入");
            return None;
        }
    };
    file.record_recent(RecentDevice {
        id,
        name,
        platform,
        last_connected_unix_ms: now_ms,
    });
    if let Err(error) = store.save(&file) {
        tracing::warn!(error = %error, "最近连接记录写盘失败");
    }
    Some(recent_device_snapshots(&file))
}

pub struct DirectoryHandle {
    pub dir: Arc<dyn yq_core::directory::Directory>,
    pub secret: SecretKey,
}

impl DirectoryHandle {
    /// Builds a [`DirectoryHandle`] from `settings` and injects the persisted
    /// `account.json` `session_token` whenever `account.server_url` matches
    /// `settings.server_url` (normalized without trailing slash).
    pub fn from_data_dir(
        data_dir: &Path,
        settings: &SettingsFile,
        secret: SecretKey,
    ) -> Option<Self> {
        let url = settings.server_url.trim();
        if url.is_empty() {
            return None;
        }
        let token = AccountSessionStore::open(data_dir)
            .and_then(|s| s.load())
            .ok()
            .filter(|acct| {
                acct.is_logged_in()
                    && acct.server_url.trim().trim_end_matches('/') == url.trim_end_matches('/')
            })
            .map(|acct| acct.session_token);
        let reg_code = effective_registration_code(url, &settings.registration_code);
        match HttpDirectory::new(url, &reg_code) {
            Ok(dir) => Some(Self {
                dir: Arc::new(dir.with_optional_account_token(token)),
                secret,
            }),
            Err(error) => {
                tracing::warn!(error = %error, "服务器地址不可用，目录保持未配置");
                None
            }
        }
    }
}

#[cfg(test)]
mod builtin_server_tests {
    use super::*;
    use yq_core::settings::{AccountPeersFile, AccountSessionFile};

    fn load_or_seed_builtin_settings(data_dir: &Path) -> SettingsFile {
        load_startup_settings(data_dir).0
    }

    #[test]
    fn startup_projects_account_flags_without_retaining_secrets_or_peer_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        SettingsStore::open(dir)
            .unwrap()
            .save(&SettingsFile {
                account_auto_trust: false,
                account_require_password: true,
                ..SettingsFile::default()
            })
            .unwrap();
        let sessions = AccountSessionStore::open(dir).unwrap();
        sessions
            .save(&AccountSessionFile {
                username: "owner".into(),
                session_token: "session-marker".into(),
                device_bound: true,
                ..AccountSessionFile::default()
            })
            .unwrap();
        AccountPeersStore::open(dir)
            .unwrap()
            .save(&AccountPeersFile {
                peer_endpoint_ids: vec!["private-peer-marker".into()],
                ..AccountPeersFile::default()
            })
            .unwrap();
        let (_, account) = load_startup_settings(dir);
        assert!(account.logged_in && account.this_device_bound);
        assert_eq!(account.username, "owner");
        assert_eq!(account.peer_count, 1);
        assert!(!account.auto_trust_peers && account.require_password);
        let json = serde_json::to_string(&account).unwrap();
        assert!(!json.contains("session-marker") && !json.contains("private-peer-marker"));

        sessions.clear().unwrap();
        let (_, logged_out) = load_startup_settings(dir);
        assert!(!logged_out.logged_in && !logged_out.this_device_bound);
        assert!(logged_out.username.is_empty());
        assert_eq!(logged_out.peer_count, 0);
    }

    #[test]
    fn fresh_install_seeds_builtin_https_server_and_preserves_explicit_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let seeded = load_or_seed_builtin_settings(tmp.path());
        assert_eq!(seeded.server_url, BUILTIN_SERVER_URL);
        assert_eq!(seeded.registration_code, BUILTIN_REGISTRATION_CODE);

        // User explicitly clears serverUrl -> persisted `""` is respected on next boot.
        save_network(tmp.path(), "", "").unwrap();
        let cleared = load_or_seed_builtin_settings(tmp.path());
        assert_eq!(cleared.server_url, "");

        // Legacy raw IP in settings + account session migrates to https://desktop.homedns.net.
        let store = SettingsStore::open(tmp.path()).unwrap();
        let mut legacy = store.load().unwrap();
        legacy.server_url = "http://107.172.127.175:8710".to_owned();
        legacy.registration_code.clear();
        store.save(&legacy).unwrap();

        AccountSessionStore::open(tmp.path())
            .unwrap()
            .save(&AccountSessionFile {
                server_url: "http://107.172.127.175:8710".to_owned(),
                username: "nightcat".to_owned(),
                session_token: "tok_test".to_owned(),
                expires_unix_ms: u64::MAX / 2,
                device_bound: true,
            })
            .unwrap();
        AccountPeersStore::open(tmp.path())
            .unwrap()
            .save(&AccountPeersFile {
                server_url: "http://107.172.127.175:8710".to_owned(),
                username: "nightcat".to_owned(),
                this_device_bound: true,
                updated_unix_ms: 1,
                peer_endpoint_ids: Vec::new(),
            })
            .unwrap();

        let migrated = load_or_seed_builtin_settings(tmp.path());
        assert_eq!(migrated.server_url, BUILTIN_SERVER_URL);
        assert_eq!(migrated.registration_code, BUILTIN_REGISTRATION_CODE);
        assert_eq!(
            AccountSessionStore::open(tmp.path())
                .unwrap()
                .load()
                .unwrap()
                .server_url,
            BUILTIN_SERVER_URL
        );
        assert_eq!(
            AccountPeersStore::open(tmp.path())
                .unwrap()
                .load()
                .unwrap()
                .server_url,
            BUILTIN_SERVER_URL
        );
    }
}
