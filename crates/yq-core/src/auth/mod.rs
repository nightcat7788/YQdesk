//! Authentication primitives for plan 2A: Argon2id password records, the
//! challenge/proof construction that never sends the password itself, rate
//! limiting of failed attempts, and the session-grace trust a reconnect may
//! use. Pure logic — no I/O — so the transport (plan Tasks 4/5) and the app
//! assembly (plan Tasks 9/11) compose these pieces with their own stores.

mod grace;
mod password;
mod rate_limit;

pub use grace::GraceTrust;
pub use password::{
    AuthError, FIXED_PASSWORD_MIN_LEN, PROOF_DOMAIN, PasswordRecord, argon2_params, compute_proof,
    proof_key, verify_proof,
};
pub use rate_limit::{FailureEntry, RateLimitConfig, RateLimiterState};

use iroh::EndpointId;

/// A node id in its JSON string form — the identity string every auth key
/// and transcript binds on. The pin file and the settings stores keep the
/// same form, so limiter keys and trust keys match across modules.
///
/// Serializing a node id cannot fail (serde sees a plain string); the
/// `expect` documents that invariant, the same way `encode_control` does.
pub(crate) fn id_json(id: &EndpointId) -> String {
    serde_json::to_string(id).expect("serializing a node id cannot fail")
}
