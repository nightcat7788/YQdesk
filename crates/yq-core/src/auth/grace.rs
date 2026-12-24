//! Session grace: after a live session's connection drops, the peer that
//! held it may reconnect within the grace window without a new prompt (plan
//! Task 13 drives the reconnection). Trust is keyed on the node id — never
//! on a short id, which a re-registration changes — and every entry expires
//! on its own deadline. Memory only: a restart forgets the grace, which is
//! the safe direction.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use iroh::EndpointId;

/// Who may reconnect under session grace, with which permission, until when.
/// `tokio`'s `Instant` (not std's) so a `start_paused` test clock drives the
/// expiry too; in production it reads the same wall clock.
pub struct GraceTrust {
    entries: Mutex<HashMap<String, (u8, tokio::time::Instant)>>,
}

impl GraceTrust {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Remembers that `remote` may reconnect with `granted` permission for
    /// `ttl` from now. A later `remember` for the same peer replaces the
    /// earlier one.
    pub fn remember(&self, remote: &EndpointId, granted: u8, ttl: Duration) {
        let deadline = tokio::time::Instant::now() + ttl;
        let mut entries = self.lock();
        entries.insert(super::id_json(remote), (granted, deadline));
    }

    /// The permission `remote` may reconnect with, or `None` = outside the
    /// grace window. Expired entries are dropped along the way.
    pub fn granted(&self, remote: &EndpointId) -> Option<u8> {
        let mut entries = self.lock();
        let now = tokio::time::Instant::now();
        entries.retain(|_, (_, deadline)| *deadline > now);
        entries
            .get(&super::id_json(remote))
            .map(|(granted, _)| *granted)
    }

    /// Removes any remembered grace grant for `remote`.
    pub fn forget(&self, remote: &EndpointId) {
        self.lock().remove(&super::id_json(remote));
    }

    /// Removes all remembered grace grants.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Locks the table; a poisoned lock (a panic in a previous holder) does
    /// not destroy the data, so it is recovered rather than propagated.
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (u8, tokio::time::Instant)>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Default for GraceTrust {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_remembered_peer_is_granted_within_the_ttl_and_gone_after() {
        let trust = GraceTrust::new();
        let peer = iroh::SecretKey::from([7u8; 32]).public();
        let stranger = iroh::SecretKey::from([8u8; 32]).public();
        trust.remember(&peer, 3, Duration::from_secs(120));

        assert_eq!(trust.granted(&peer), Some(3));
        assert_eq!(trust.granted(&stranger), None);

        // Still inside the grace window; tokio's paused clock advances on
        // sleep, so this is instant in the test.
        tokio::time::sleep(Duration::from_secs(119)).await;
        assert_eq!(trust.granted(&peer), Some(3));

        // One second past the TTL the grant is gone.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(trust.granted(&peer), None);
    }

    #[tokio::test(start_paused = true)]
    async fn forget_and_clear_revoke_grace_grants_immediately() {
        let trust = GraceTrust::new();
        let peer_a = iroh::SecretKey::from([1u8; 32]).public();
        let peer_b = iroh::SecretKey::from([2u8; 32]).public();
        trust.remember(&peer_a, 3, Duration::from_secs(120));
        trust.remember(&peer_b, 1, Duration::from_secs(120));

        trust.forget(&peer_a);
        assert_eq!(trust.granted(&peer_a), None);
        assert_eq!(trust.granted(&peer_b), Some(1));

        trust.clear();
        assert_eq!(trust.granted(&peer_b), None);
    }
}
