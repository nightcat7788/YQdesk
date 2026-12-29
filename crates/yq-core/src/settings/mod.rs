//! Persistent settings for the app's data directory: one JSON file per
//! store — `settings.json` (server address, registration code, alias,
//! short-id cache, LAN discovery switch, and the three auth-mode booleans of
//! plan Task 11 — which admitting rungs the machine uses), `password.json`
//! (the fixed access password's Argon2id record and the code-refresh policy
//! — only the record is ever stored, never a plaintext password and never
//! the temporary verification code, ruling R-2A-3), `trusted_devices.json`
//! (the persistent trust list, keyed on the node id's JSON string), and
//! `auth_state.json` (the rate limiter's failure counters, so a lockout
//! survives a restart — plan Review Focus 1).
//!
//! Every write goes through [`write_replaced`] — temporary file, flush to
//! disk, rename over the target — so a crash can never leave a half-written
//! file under the real name. Every read is bounded and tolerant: a missing
//! file reads as that store's defaults, a corrupt one is reported as
//! [`SettingsError::Corrupt`] and never panics.

mod file;
mod stores;

pub use file::write_replaced;
pub use stores::{
    AccountPeersFile, AccountPeersStore, AccountSessionFile, AccountSessionStore, AuthStateFile,
    CodeRefresh, KeymapBinding, KeymapPreset, MAX_DEVICE_TAG_CHARS, MAX_DEVICE_TAGS,
    MAX_HEALTH_SUMMARY_CHARS, MAX_RECENT_DEVICES, MacroStep, PasswordFile, PasswordStoreFile,
    ROUTE_MODE_AUTO, ROUTE_MODE_GNB_FIRST, ROUTE_MODE_STANDARD, RecentDevice, SavedPortForwardRule,
    SettingsFile, SettingsStore, ShortcutMacro, TrustedDevices, TrustedEntry, WolBinding,
    normalize_device_id, normalize_network_route_mode, parse_share_text, sanitize_device_tags,
    sanitize_health_summary,
};

/// Everything the settings stores can fail with. `Corrupt` carries the path
/// and serde's message: a serde complaint about a wrongly-typed value quotes
/// the value it saw, so a fragment of the file's content can appear in the
/// string (Task 3's review S2). Our own writer never produces such shapes and
/// nothing logs these errors, but a caller must not treat `Corrupt`'s text as
/// content-free.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("settings io: {0}")]
    Io(#[from] std::io::Error),
    #[error("settings file corrupt: {0}")]
    Corrupt(String),
}
