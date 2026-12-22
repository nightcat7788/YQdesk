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
    AuthStateFile, CodeRefresh, PasswordFile, PasswordStoreFile, SettingsFile, SettingsStore,
    TrustedDevices, TrustedEntry,
};

/// Everything the settings stores can fail with. `Corrupt` carries the path
/// and the parse problem — never the file's content — so nothing secret can
/// leak out through an error string.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("settings io: {0}")]
    Io(#[from] std::io::Error),
    #[error("settings file corrupt: {0}")]
    Corrupt(String),
}
