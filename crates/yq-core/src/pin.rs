//! Identity pinning: remembering each controlled machine's public key under a
//! stable label, so a controller can refuse a machine whose key changed since
//! the last visit.
//!
//! [`PinStore`] keeps one JSON file (`pinned_nodes.json`) in a caller-chosen
//! directory: an ordered map from label to public key, each key stored in its
//! JSON string form. [`PinStore::remember`] replaces the file atomically —
//! write to a temporary file next to the target, then rename — so a crash can
//! never leave a half-written pin file behind.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use iroh::EndpointId;
use serde_json::{Map, Value};

/// The file inside the store directory holding the label → key table.
const PIN_FILE: &str = "pinned_nodes.json";

/// What [`PinStore::check`] found for a label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinCheck {
    /// No key is stored under this label yet.
    New,
    /// The stored key matches the presented one.
    Known,
    /// The stored key differs from the presented one.
    Changed,
}

/// Everything that can go wrong while reading or writing the pin file.
#[derive(Debug, thiserror::Error)]
pub enum PinError {
    #[error("i/o: {0}")]
    Io(#[source] std::io::Error),
    #[error("the stored pin file is corrupt: {0}")]
    Corrupt(String),
}

/// The label → public key table, backed by one JSON file on disk.
#[derive(Debug)]
pub struct PinStore {
    file: PathBuf,
}

impl PinStore {
    /// Opens (but does not create) the pin store in `dir`.
    ///
    /// A missing file is an empty store; a file that does not parse as the
    /// label → key table is [`PinError::Corrupt`].
    pub fn open(dir: &Path) -> Result<PinStore, PinError> {
        let file = dir.join(PIN_FILE);
        read_map(&file)?;
        Ok(PinStore { file })
    }

    /// Classifies the key presented for `label` against the stored one.
    pub fn check(&self, label: &str, id: &EndpointId) -> Result<PinCheck, PinError> {
        let presented = key_value(id)?;
        Ok(match read_map(&self.file)?.get(label) {
            None => PinCheck::New,
            Some(stored) if *stored == presented => PinCheck::Known,
            Some(_) => PinCheck::Changed,
        })
    }

    /// Stores `id` under `label`, replacing the pin file atomically.
    pub fn remember(&self, label: &str, id: &EndpointId) -> Result<(), PinError> {
        let mut map = read_map(&self.file)?;
        map.insert(label.to_string(), key_value(id)?);
        let text = serde_json::to_string(&map).map_err(io_error)?;
        crate::settings::write_replaced(&self.file, text.as_bytes()).map_err(|e| match e {
            crate::settings::SettingsError::Io(io) => PinError::Io(io),
            other => PinError::Io(std::io::Error::other(other.to_string())),
        })
    }

    /// The key stored under `label`, in its JSON string form (`None` when the
    /// label has no entry). `check` only reports *that* a key changed; this
    /// reports *which* key was pinned, for the change error message.
    pub(crate) fn stored_key(&self, label: &str) -> Result<Option<String>, PinError> {
        Ok(read_map(&self.file)?
            .get(label)
            .map(|value| value.to_string()))
    }
}

/// Reads and parses the pin file; a missing file is an empty table.
fn read_map(file: &Path) -> Result<Map<String, Value>, PinError> {
    const MAX_PIN_BYTES: u64 = 8 * 1024 * 1024;
    let meta = match std::fs::metadata(file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(PinError::Io(e)),
    };
    if meta.len() > MAX_PIN_BYTES {
        return Err(PinError::Corrupt(format!(
            "pin file exceeds {MAX_PIN_BYTES} bytes"
        )));
    }
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(PinError::Io(e)),
    };
    serde_json::from_str(&text).map_err(|e| PinError::Corrupt(e.to_string()))
}

/// The public key as the JSON value `serde_json` writes for it, the same shape
/// `remember` stores and the pin file keeps.
fn key_value(id: &EndpointId) -> Result<Value, PinError> {
    serde_json::to_value(id).map_err(io_error)
}

/// Serializing an in-memory public key cannot fail in practice; route any
/// error through the typed I/O error so callers keep a single failure shape.
fn io_error(e: serde_json::Error) -> PinError {
    PinError::Io(std::io::Error::other(e))
}
