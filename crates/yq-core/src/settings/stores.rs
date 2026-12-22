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

/// serde 默认的验证方式开关（Task 11 的 auth_mode；[`SettingsFile::default`]
/// 同值）：旧 settings.json 里没有这些字段——读出来按今天的装配行为（挑
/// 战档与弹窗档都开、双重验证关），不是把老用户锁在门外。
fn default_auth_on() -> bool {
    true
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
    /// 验证码连接（auth_mode，Task 11）：临时验证码/访问密码的挑战档。
    #[serde(default = "default_auth_on")]
    pub auth_code: bool,
    /// 免密连接（auth_mode）：可信名单没接住时弹窗问人。
    #[serde(default = "default_auth_on")]
    pub auth_prompt: bool,
    /// 双重验证（auth_mode）：挑战过后再弹窗，同意才 `Welcome`。
    #[serde(default)]
    pub auth_dual: bool,
}

impl Default for SettingsFile {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            registration_code: String::new(),
            device_alias: String::new(),
            short_id: None,
            lan_discovery: true,
            auth_code: true,
            auth_prompt: true,
            auth_dual: false,
        }
    }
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

    /// Persists the table, pruned and bounded first (ruling R-2A-12):
    /// entries whose lockout expired and whose failure window closed are
    /// dropped, then the oldest, until at most [`AUTH_STATE_MAX_ENTRIES`]
    /// entries are written — a flood of fresh keys must not grow
    /// `auth_state.json` without bound. The failure window is the default
    /// limiter's: the persisted format is owned here and the shipped
    /// configuration is the default one.
    pub fn save(&self, entries: &BTreeMap<String, FailureEntry>) -> Result<(), SettingsError> {
        let now = unix_ms_now();
        let window_ms = RateLimitConfig::default().window.as_millis() as u64;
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
            // Expired ones are gone already; drop the oldest, a stable
            // order by (first failure, key).
            let mut by_age: Vec<(u64, String)> = kept
                .iter()
                .map(|(key, entry)| (entry.first_unix_ms, key.clone()))
                .collect();
            by_age.sort_unstable();
            by_age.truncate(kept.len() - AUTH_STATE_MAX_ENTRIES);
            for (_, key) in by_age {
                kept.remove(&key);
            }
        }
        write_replaced(&self.path, &json_bytes(&kept)?)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{SystemTime, UNIX_EPOCH};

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
            auth_code: false,
            auth_prompt: true,
            auth_dual: true,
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
}
