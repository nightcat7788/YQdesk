//! In-memory [`Directory`] fake for tests: no network, deterministic IDs.
//!
//! Every trait method wraps its synchronous logic in
//! `Box::pin(std::future::ready(..))`, so the logic runs at call time and the
//! returned future is a ready value.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use iroh::{EndpointAddr, SecretKey};

use super::proto::{DeviceRow, LookupReply};
use super::{Directory, DirectoryError};

/// The first short ID handed out; every next device gets the following
/// number (deterministic, increasing, nine digits).
const FIRST_SHORT_ID: u64 = 123_456_789;

struct DeviceEntry {
    short_id: String,
    public_key: String,
    name: String,
    online: bool,
    last_seen_unix_ms: Option<u64>,
    addr: Option<EndpointAddr>,
    /// Set by [`FakeDirectory::set_addr_override`]; wins over `addr` in
    /// lookups (the directory-poisoning case).
    addr_override: Option<EndpointAddr>,
}

#[derive(Default)]
struct FakeState {
    /// Keyed by the device's public key id string.
    devices: HashMap<String, DeviceEntry>,
    next_id: u64,
    relay_url: Option<String>,
    /// When set, `register` rejects every other code with the same error the
    /// server gives; when unset, the code parameter is ignored — each test
    /// case picks its own (ruling R-2A-4).
    registration_code: Option<String>,
}

/// Current wall-clock time in unix milliseconds.
fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct FakeDirectory {
    state: Mutex<FakeState>,
    /// How many times `publish` was called (the heartbeat tests count ticks
    /// through it; Task 10's `presence_publishes_on_addr_change`).
    publish_calls: AtomicUsize,
}

impl FakeDirectory {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(FakeState::default()),
            publish_calls: AtomicUsize::new(0),
        }
    }

    /// How many times `publish` was called so far.
    pub fn publish_count(&self) -> usize {
        self.publish_calls.load(Ordering::SeqCst)
    }

    /// Configures the relay address the fake hands out (unset: `relay` reads
    /// `None`, as it does before Task 8's relay exists).
    pub fn with_relay(self, url: &str) -> Self {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .relay_url = Some(url.to_string());
        self
    }

    /// When set, `register` validates the registration code (a wrong one is
    /// the same `Status(401)` the server gives); unset, it ignores the
    /// parameter — each test case picks its own (ruling R-2A-4).
    pub fn with_registration_code(self, code: &str) -> Self {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .registration_code = Some(code.to_string());
        self
    }

    /// The device's short ID once registered.
    pub fn short_id_of(&self, secret: &SecretKey) -> Option<String> {
        let key = secret.public().to_string();
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .devices
            .get(&key)
            .map(|entry| entry.short_id.clone())
    }

    /// Marks the device as seen outside the online window: later lookups read
    /// offline with no address, exactly as the server answers stale presence.
    pub fn set_offline(&self, secret: &SecretKey) {
        let key = secret.public().to_string();
        if let Some(entry) = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .devices
            .get_mut(&key)
        {
            entry.online = false;
        }
    }

    /// Overrides the address lookups return for this device (the
    /// directory-poisoning case).
    pub fn set_addr_override(&self, secret: &SecretKey, addr: EndpointAddr) {
        let key = secret.public().to_string();
        if let Some(entry) = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .devices
            .get_mut(&key)
        {
            entry.addr_override = Some(addr);
        }
    }

    fn register_sync(
        &self,
        secret: &SecretKey,
        name: &str,
        // The fake keeps no device record for the platform (the server does,
        // but no reply ever carries it back).
        _platform: &str,
        registration_code: &str,
    ) -> Result<String, DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(expected) = &state.registration_code
            && expected != registration_code
        {
            // The same error the server gives for a wrong code (R-2A-4):
            // no message distinguishes it from an unknown key.
            return Err(DirectoryError::Status(401));
        }
        let key = secret.public().to_string();
        if let Some(entry) = state.devices.get(&key) {
            return Ok(entry.short_id.clone());
        }
        let short_id = (FIRST_SHORT_ID + state.next_id).to_string();
        state.next_id += 1;
        state.devices.insert(
            key.clone(),
            DeviceEntry {
                short_id: short_id.clone(),
                public_key: key,
                name: name.to_string(),
                online: false,
                last_seen_unix_ms: None,
                addr: None,
                addr_override: None,
            },
        );
        Ok(short_id)
    }

    fn publish_sync(&self, secret: &SecretKey, addr: &EndpointAddr) -> Result<(), DirectoryError> {
        self.publish_calls.fetch_add(1, Ordering::SeqCst);
        let key = secret.public().to_string();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = state.devices.get_mut(&key) else {
            // Presence from a key the directory does not know is rejected the
            // same way the server rejects it.
            return Err(DirectoryError::Status(401));
        };
        entry.addr = Some(addr.clone());
        entry.online = true;
        entry.last_seen_unix_ms = Some(unix_ms());
        Ok(())
    }

    fn lookup_sync(&self, short_id: &str) -> Result<LookupReply, DirectoryError> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = state.devices.values().find(|e| e.short_id == short_id) else {
            // The same status the server gives for an unknown short ID: 404.
            return Err(DirectoryError::Status(404));
        };
        Ok(LookupReply {
            public_key: entry.public_key.clone(),
            short_id: entry.short_id.clone(),
            name: entry.name.clone(),
            online: entry.online,
            // Stale presence carries no address, exactly as the server
            // answers (`online=false, endpoint_addr=null`).
            endpoint_addr: if entry.online {
                entry.addr_override.clone().or_else(|| entry.addr.clone())
            } else {
                None
            },
            last_seen_unix_ms: entry.last_seen_unix_ms,
        })
    }

    fn devices_sync(&self) -> Result<Vec<DeviceRow>, DirectoryError> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rows: Vec<DeviceRow> = state
            .devices
            .values()
            .map(|entry| DeviceRow {
                short_id: entry.short_id.clone(),
                name: entry.name.clone(),
                online: entry.online,
            })
            .collect();
        rows.sort_by(|a, b| a.short_id.cmp(&b.short_id));
        Ok(rows)
    }

    fn relay_sync(&self) -> Result<Option<String>, DirectoryError> {
        Ok(self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .relay_url
            .clone())
    }
}

impl Default for FakeDirectory {
    fn default() -> Self {
        Self::new()
    }
}

impl Directory for FakeDirectory {
    fn register(
        &self,
        secret: &SecretKey,
        name: &str,
        platform: &str,
        registration_code: &str,
    ) -> Pin<Box<dyn Future<Output = Result<String, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.register_sync(
            secret,
            name,
            platform,
            registration_code,
        )))
    }

    fn publish(
        &self,
        secret: &SecretKey,
        addr: &EndpointAddr,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.publish_sync(secret, addr)))
    }

    fn lookup(
        &self,
        _secret: &SecretKey,
        short_id: &str,
    ) -> Pin<Box<dyn Future<Output = Result<LookupReply, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.lookup_sync(short_id)))
    }

    fn devices(
        &self,
        _secret: &SecretKey,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.devices_sync()))
    }

    fn relay(
        &self,
        _secret: &SecretKey,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.relay_sync()))
    }
}
