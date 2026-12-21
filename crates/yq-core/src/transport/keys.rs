//! Node key persistence: read the stored key, replace it only when it cannot
//! be read, and never silently overwrite one.
//!
//! The rule (design 7.1, the node identity must survive a restart): a stored
//! key is used as-is; with nothing stored a fresh key is generated and saved;
//! with a stored key that cannot be read back, it is first moved aside — if
//! even that fails the error is returned and the unreadable key is left
//! untouched — and the replacement is reported to the caller, whose machine
//! identity has changed. Where and how the key is protected on disk is up to
//! the [`SecretStore`] implementation; this module does no I/O of its own.

use iroh::SecretKey;

/// Storage for the node secret key. `load` returns `Ok(None)` when nothing
/// has been stored yet; `discard` moves aside or deletes a key that cannot be
/// read back so the next `save` starts from a clean state; `save` replaces
/// unconditionally.
pub trait SecretStore: Send + Sync {
    fn load(&self) -> Result<Option<SecretKey>, KeyStoreError>;
    fn discard(&self) -> Result<(), KeyStoreError>;
    fn save(&self, key: &SecretKey) -> Result<(), KeyStoreError>;
}

/// Errors from a [`SecretStore`] implementation.
#[derive(Debug, thiserror::Error)]
#[error("key store: {0}")]
pub struct KeyStoreError(pub String);

/// A node key together with what happened to the one stored before it.
#[derive(Debug)]
pub struct NodeKey {
    /// The key to run this node with.
    pub key: SecretKey,
    /// A stored key existed but could not be read back and was replaced: the
    /// node's identity has changed, and the caller must tell the user.
    pub replaced_unreadable: bool,
}

/// Loads the stored node key, or creates and saves a fresh one.
///
/// - stored: use it, [`NodeKey::replaced_unreadable`] is `false`;
/// - nothing stored: generate, save, `false`;
/// - stored but unreadable: log one `warn`, `discard` it first — if the
///   discard fails the error is returned and the unreadable key is not
///   overwritten — then generate, save, `true`.
pub fn load_or_create(store: &dyn SecretStore) -> Result<NodeKey, KeyStoreError> {
    match store.load() {
        Ok(Some(key)) => Ok(NodeKey {
            key,
            replaced_unreadable: false,
        }),
        Ok(None) => {
            let key = SecretKey::generate();
            store.save(&key)?;
            Ok(NodeKey {
                key,
                replaced_unreadable: false,
            })
        }
        Err(e) => {
            tracing::warn!(error = %e, "the stored node key could not be read; replacing it");
            store.discard()?;
            let key = SecretKey::generate();
            store.save(&key)?;
            Ok(NodeKey {
                key,
                replaced_unreadable: true,
            })
        }
    }
}
