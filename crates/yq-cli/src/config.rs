//! Local configuration, `node.key` (Windows DPAPI compatible with `yq-ffi`),
//! built-in `https://desktop.homedns.net` server defaults, and account session
//! helpers for `yq-cli`.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(not(windows))]
use iroh::SecretKey;
use yq_core::directory::HttpDirectory;
use yq_core::settings::{
    AccountPeersFile, AccountPeersStore, AccountSessionFile, AccountSessionStore, SettingsFile,
    SettingsStore,
};
#[cfg(not(windows))]
use yq_core::transport::keys::{KeyStoreError, SecretStore};
use yq_core::transport::keys::{NodeKey, load_or_create};

/// Built-in official HTTPS directory & relay server URL (matches `yq-ffi`).
pub const BUILTIN_SERVER_URL: &str = "https://desktop.homedns.net";

/// Built-in registration code paired with [`BUILTIN_SERVER_URL`] (matches `yq-ffi`).
pub const BUILTIN_REGISTRATION_CODE: &str = "yq-UqqHhkYq4bbpQGjmjikEtGsn";

const LEGACY_BUILTIN_URLS: &[&str] = &[
    "http://107.172.127.175:8710",
    "https://107.172.127.175:8710",
    "http://desktop.homedns.net",
];

pub fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn local_host_name() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/usr/sbin/scutil")
            .args(["--get", "ComputerName"])
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !s.is_empty() {
                return s;
            }
        }
        if let Ok(out) = std::process::Command::new("/bin/hostname")
            .arg("-s")
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !s.is_empty() {
                return s;
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        for path in ["/etc/hostname", "/proc/sys/kernel/hostname"] {
            if let Ok(raw) = std::fs::read_to_string(path) {
                let s = raw.trim().to_owned();
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    if let Ok(v) = std::env::var("COMPUTERNAME")
        && !v.trim().is_empty()
    {
        return v.trim().to_owned();
    }
    if let Ok(v) = std::env::var("HOSTNAME")
        && !v.trim().is_empty()
    {
        return v.trim().trim_end_matches(".local").to_owned();
    }
    match std::env::consts::OS {
        "macos" => "Mac".to_owned(),
        "linux" => "Linux-PC".to_owned(),
        _ => "YQdesk-CLI".to_owned(),
    }
}

pub fn current_platform() -> &'static str {
    std::env::consts::OS
}

/// Resolves the active data directory:
/// 1. Explicit `--data-dir` flag
/// 2. `YQDESK_DATA_DIR` environment variable
/// 3. `%LOCALAPPDATA%\YQdesk` on Windows, `~/.local/share/YQdesk` on Unix
pub fn resolve_data_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit
        && !p.as_os_str().is_empty()
    {
        return p.to_path_buf();
    }
    if let Some(dir) = std::env::var_os("YQDESK_DATA_DIR") {
        let s = dir.to_string_lossy().trim().to_owned();
        if !s.is_empty() {
            return PathBuf::from(s);
        }
    }
    #[cfg(windows)]
    {
        if let Some(base) = std::env::var_os("LOCALAPPDATA")
            && !base.is_empty()
        {
            return PathBuf::from(base).join("YQdesk");
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("YQdesk");
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("yqdesk-data")
}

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

/// Loaded CLI runtime context from `<data_dir>`.
pub struct CliContext {
    pub data_dir: PathBuf,
    pub node_key: NodeKey,
    pub settings: SettingsFile,
    pub server_url: String,
    pub registration_code: String,
    pub account: AccountSessionFile,
    pub account_peers: AccountPeersFile,
}

impl CliContext {
    pub fn load(
        explicit_data_dir: Option<&Path>,
        server_override: Option<&str>,
    ) -> Result<Self, String> {
        let data_dir = resolve_data_dir(explicit_data_dir);
        std::fs::create_dir_all(&data_dir)
            .map_err(|e| format!("无法创建数据目录 {}：{e}", data_dir.display()))?;

        let node_key = load_or_create_cli_node_key(&data_dir)?;
        let settings = load_or_seed_settings(&data_dir);

        let server_url = match server_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ov) => ov.trim_end_matches('/').to_owned(),
            None => settings.server_url.trim().trim_end_matches('/').to_owned(),
        };
        let registration_code =
            effective_registration_code(&server_url, &settings.registration_code);

        let account = AccountSessionStore::open(&data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();
        let account_peers = AccountPeersStore::open(&data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();

        Ok(Self {
            data_dir,
            node_key,
            settings,
            server_url,
            registration_code,
            account,
            account_peers,
        })
    }

    pub fn device_display_name(&self) -> String {
        let alias = self.settings.device_alias.trim();
        if alias.is_empty() {
            local_host_name()
        } else {
            alias.to_owned()
        }
    }

    pub fn active_account_token(&self) -> Option<String> {
        let now = unix_ms_now();
        if self.account.is_logged_in()
            && (self.account.expires_unix_ms == 0 || self.account.expires_unix_ms > now)
            && (self.account.server_url.trim().is_empty()
                || self
                    .account
                    .server_url
                    .trim()
                    .trim_end_matches('/')
                    .eq_ignore_ascii_case(&self.server_url))
        {
            Some(self.account.session_token.clone())
        } else {
            None
        }
    }

    pub fn build_directory(&self) -> Result<Option<HttpDirectory>, String> {
        if self.server_url.is_empty() {
            return Ok(None);
        }
        let mut dir = HttpDirectory::new(&self.server_url, &self.registration_code)
            .map_err(|e| format!("无效的目录服务器地址 ({})：{e}", self.server_url))?;
        if let Some(tok) = self.active_account_token() {
            dir = dir.with_account_token(tok);
        }
        Ok(Some(dir))
    }
}

fn load_or_seed_settings(data_dir: &Path) -> SettingsFile {
    let exists = data_dir.join("settings.json").exists();
    let Ok(store) = SettingsStore::open(data_dir) else {
        return SettingsFile {
            server_url: BUILTIN_SERVER_URL.to_owned(),
            registration_code: BUILTIN_REGISTRATION_CODE.to_owned(),
            ..SettingsFile::default()
        };
    };
    let mut settings = store.load().unwrap_or_default();
    let mut changed = false;

    if !exists {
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
    settings
}

fn load_or_create_cli_node_key(data_dir: &Path) -> Result<NodeKey, String> {
    let key_path = data_dir.join("node.key");
    #[cfg(windows)]
    {
        let store = yq_platform_windows::dpapi::DpapiFileStore::new(key_path);
        load_or_create(&store).map_err(|e| format!("读取节点密钥失败：{e}"))
    }
    #[cfg(not(windows))]
    {
        let store = PlainFileSecretStore { path: key_path };
        load_or_create(&store).map_err(|e| format!("读取节点密钥失败：{e}"))
    }
}

#[cfg(not(windows))]
struct PlainFileSecretStore {
    path: PathBuf,
}

#[cfg(not(windows))]
impl SecretStore for PlainFileSecretStore {
    fn load(&self) -> Result<Option<SecretKey>, KeyStoreError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let raw: [u8; 32] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| KeyStoreError("invalid node key length".into()))?;
                Ok(Some(SecretKey::from_bytes(&raw)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(KeyStoreError(e.to_string())),
        }
    }

    fn discard(&self) -> Result<(), KeyStoreError> {
        if !self.path.exists() {
            return Ok(());
        }
        let aside = self
            .path
            .with_file_name(format!("node.key.unreadable-{}", unix_ms_now()));
        std::fs::rename(&self.path, aside).map_err(|e| KeyStoreError(e.to_string()))
    }

    fn save(&self, key: &SecretKey) -> Result<(), KeyStoreError> {
        yq_core::settings::write_replaced(&self.path, &key.to_bytes())
            .map_err(|e| KeyStoreError(e.to_string()))
    }
}
