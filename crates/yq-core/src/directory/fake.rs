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

use super::proto::{
    AccountAuthReply, AccountBindDeviceRequest, AccountDeviceMetaRequest, CreateShareReply,
    CreateShareRequest, DeviceRow, LookupReply, RevokeShareRequest,
};
use super::{Directory, DirectoryError};

/// The first short ID handed out; every next device gets the following
/// number (deterministic, increasing, nine digits).
const FIRST_SHORT_ID: u64 = 123_456_789;

struct DeviceEntry {
    short_id: String,
    public_key: String,
    name: String,
    platform: String,
    alias: String,
    wol_mac: String,
    wol_broadcast: String,
    account_id: Option<u64>,
    online: bool,
    last_seen_unix_ms: Option<u64>,
    addr: Option<EndpointAddr>,
    /// Set by [`FakeDirectory::set_addr_override`]; wins over `addr` in
    /// lookups (the directory-poisoning case).
    addr_override: Option<EndpointAddr>,
}

struct FakeAccount {
    id: u64,
    username: String,
    password: String,
}

#[allow(dead_code)]
struct FakeShare {
    share_id: String,
    share_token: String,
    owner_public_key: String,
    device_name: String,
    temp_code: String,
    expires_unix_ms: u64,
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
    /// Keyed by lowercase username.
    accounts: HashMap<String, FakeAccount>,
    next_account_id: u64,
    /// `session_token -> account_id`.
    sessions: HashMap<String, u64>,
    next_session_seq: u64,
    /// Optional default account token attached to this handle.
    account_token: Option<String>,
    /// Active time-limited read-only share entries keyed by `share_id`.
    shares: HashMap<String, FakeShare>,
    next_share_seq: u64,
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
        platform: &str,
        registration_code: &str,
    ) -> Result<String, DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let token_ok = state
            .account_token
            .as_ref()
            .is_some_and(|t| state.sessions.contains_key(t));
        if !token_ok
            && let Some(expected) = &state.registration_code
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
                platform: platform.to_string(),
                alias: String::new(),
                wol_mac: String::new(),
                wol_broadcast: String::new(),
                account_id: None,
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

    fn to_device_row(entry: &DeviceEntry) -> DeviceRow {
        let display_name = if entry.alias.trim().is_empty() {
            entry.name.clone()
        } else {
            entry.alias.clone()
        };
        DeviceRow {
            short_id: entry.short_id.clone(),
            name: display_name,
            online: entry.online,
            platform: entry.platform.clone(),
            public_key: entry.public_key.clone(),
            alias: entry.alias.clone(),
            hostname: entry.name.clone(),
            wol_mac: entry.wol_mac.clone(),
            wol_broadcast: entry.wol_broadcast.clone(),
            last_seen_unix_ms: entry.last_seen_unix_ms,
            account_bound: entry.account_id.is_some(),
        }
    }

    fn devices_sync(&self, secret: &SecretKey) -> Result<Vec<DeviceRow>, DirectoryError> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let caller_key = secret.public().to_string();
        let token_account = match state.account_token.as_deref() {
            Some(token) => Some(
                *state
                    .sessions
                    .get(token)
                    .ok_or(DirectoryError::Status(401))?,
            ),
            None => None,
        };
        let effective_account =
            token_account.or_else(|| state.devices.get(&caller_key).and_then(|d| d.account_id));
        let mut rows: Vec<DeviceRow> = if let Some(acct_id) = effective_account {
            state
                .devices
                .values()
                .filter(|e| e.account_id == Some(acct_id))
                .map(Self::to_device_row)
                .collect()
        } else if state.accounts.is_empty() {
            state.devices.values().map(Self::to_device_row).collect()
        } else {
            state
                .devices
                .get(&caller_key)
                .map(Self::to_device_row)
                .into_iter()
                .collect()
        };
        rows.sort_by(|a, b| a.short_id.cmp(&b.short_id));
        Ok(rows)
    }

    pub fn set_account_token(&self, token: Option<String>) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .account_token = token.filter(|t| !t.trim().is_empty());
    }

    fn account_register_sync(
        &self,
        username: &str,
        password: &str,
        registration_code: &str,
    ) -> Result<AccountAuthReply, DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(expected) = &state.registration_code
            && expected != registration_code
        {
            return Err(DirectoryError::Status(401));
        }
        let trimmed = username.trim();
        let valid_user = (3..=64).contains(&trimmed.len())
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'@'));
        if !valid_user || !(8..=128).contains(&password.chars().count()) {
            return Err(DirectoryError::Status(400));
        }
        let key = trimmed.to_ascii_lowercase();
        if state.accounts.contains_key(&key) {
            return Err(DirectoryError::Status(409));
        }
        state.next_account_id += 1;
        let id = state.next_account_id;
        state.accounts.insert(
            key,
            FakeAccount {
                id,
                username: trimmed.to_string(),
                password: password.to_string(),
            },
        );
        state.next_session_seq += 1;
        let token = format!("fake-session-{}-{}", id, state.next_session_seq);
        state.sessions.insert(token.clone(), id);
        Ok(AccountAuthReply {
            username: trimmed.to_string(),
            session_token: token,
            expires_unix_ms: unix_ms().saturating_add(90 * 24 * 3600 * 1000),
        })
    }

    fn account_login_sync(
        &self,
        username: &str,
        password: &str,
    ) -> Result<AccountAuthReply, DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let key = username.trim().to_ascii_lowercase();
        let Some(acct) = state.accounts.get(&key) else {
            return Err(DirectoryError::Status(401));
        };
        if acct.password != password {
            return Err(DirectoryError::Status(401));
        }
        let id = acct.id;
        let stored_name = acct.username.clone();
        state.next_session_seq += 1;
        let token = format!("fake-session-{}-{}", id, state.next_session_seq);
        state.sessions.insert(token.clone(), id);
        Ok(AccountAuthReply {
            username: stored_name,
            session_token: token,
            expires_unix_ms: unix_ms().saturating_add(90 * 24 * 3600 * 1000),
        })
    }

    fn account_logout_sync(&self, token: &str) -> Result<(), DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.sessions.remove(token).is_none() {
            return Err(DirectoryError::Status(401));
        }
        Ok(())
    }

    fn account_devices_sync(&self, token: &str) -> Result<Vec<DeviceRow>, DirectoryError> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(&acct_id) = state.sessions.get(token) else {
            return Err(DirectoryError::Status(401));
        };
        let mut rows: Vec<DeviceRow> = state
            .devices
            .values()
            .filter(|e| e.account_id == Some(acct_id))
            .map(Self::to_device_row)
            .collect();
        rows.sort_by(|a, b| a.short_id.cmp(&b.short_id));
        Ok(rows)
    }

    fn account_bind_device_sync(
        &self,
        secret: &SecretKey,
        token: &str,
        req: &AccountBindDeviceRequest,
    ) -> Result<DeviceRow, DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(&acct_id) = state.sessions.get(token) else {
            return Err(DirectoryError::Status(401));
        };
        let key = secret.public().to_string();
        let Some(entry) = state.devices.get_mut(&key) else {
            return Err(DirectoryError::Status(401));
        };
        entry.account_id = Some(acct_id);
        if let Some(alias) = &req.alias {
            entry.alias = alias.trim().to_string();
        }
        if let Some(mac) = &req.wol_mac {
            entry.wol_mac = mac.trim().to_string();
        }
        if let Some(broadcast) = &req.wol_broadcast {
            entry.wol_broadcast = broadcast.trim().to_string();
        }
        Ok(Self::to_device_row(entry))
    }

    fn account_unbind_device_sync(
        &self,
        token: &str,
        short_id: &str,
    ) -> Result<(), DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(&acct_id) = state.sessions.get(token) else {
            return Err(DirectoryError::Status(401));
        };
        let Some(entry) = state
            .devices
            .values_mut()
            .find(|e| e.short_id == short_id && e.account_id == Some(acct_id))
        else {
            return Err(DirectoryError::Status(404));
        };
        entry.account_id = None;
        Ok(())
    }

    fn account_update_device_meta_sync(
        &self,
        token: &str,
        short_id: &str,
        req: &AccountDeviceMetaRequest,
    ) -> Result<DeviceRow, DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(&acct_id) = state.sessions.get(token) else {
            return Err(DirectoryError::Status(401));
        };
        let Some(entry) = state
            .devices
            .values_mut()
            .find(|e| e.short_id == short_id && e.account_id == Some(acct_id))
        else {
            return Err(DirectoryError::Status(404));
        };
        if let Some(alias) = &req.alias {
            entry.alias = alias.trim().to_string();
        }
        if let Some(mac) = &req.wol_mac {
            entry.wol_mac = mac.trim().to_string();
        }
        if let Some(broadcast) = &req.wol_broadcast {
            entry.wol_broadcast = broadcast.trim().to_string();
        }
        Ok(Self::to_device_row(entry))
    }

    fn relay_sync(&self) -> Result<Option<String>, DirectoryError> {
        Ok(self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .relay_url
            .clone())
    }

    fn create_share_sync(
        &self,
        secret: &SecretKey,
        req: &CreateShareRequest,
    ) -> Result<CreateShareReply, DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let key = secret.public().to_string();
        let Some(dev) = state.devices.get(&key) else {
            return Err(DirectoryError::Status(401));
        };
        if req.temp_code.trim().is_empty() || req.temp_code.len() > 128 {
            return Err(DirectoryError::Status(400));
        }
        let ttl_secs = if req.ttl_secs == 0 {
            900
        } else {
            req.ttl_secs.min(3_600)
        };
        let device_name = if req.device_name.trim().is_empty() {
            dev.name.clone()
        } else {
            req.device_name.trim().to_string()
        };
        let now = unix_ms();
        state.shares.retain(|_, s| s.expires_unix_ms > now);
        state.next_share_seq += 1;
        let seq = state.next_share_seq;
        let share_id = format!("fake_share_id_{seq}");
        let share_token = format!("fake_share_tok_{seq}");
        let share_path = format!("/s/{share_token}");
        let expires_unix_ms = now.saturating_add(u64::from(ttl_secs) * 1_000);
        state.shares.insert(
            share_id.clone(),
            FakeShare {
                share_id: share_id.clone(),
                share_token: share_token.clone(),
                owner_public_key: key,
                device_name,
                temp_code: req.temp_code.trim().to_string(),
                expires_unix_ms,
            },
        );
        Ok(CreateShareReply {
            share_id,
            share_token,
            share_path,
            expires_unix_ms,
        })
    }

    fn revoke_share_sync(
        &self,
        secret: &SecretKey,
        req: &RevokeShareRequest,
    ) -> Result<(), DirectoryError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let key = secret.public().to_string();
        if !state.devices.contains_key(&key) {
            return Err(DirectoryError::Status(401));
        }
        let owned = state
            .shares
            .get(&req.share_id)
            .is_some_and(|s| s.owner_public_key == key);
        if !owned {
            return Err(DirectoryError::Status(404));
        }
        state.shares.remove(&req.share_id);
        Ok(())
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
        secret: &SecretKey,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.devices_sync(secret)))
    }

    fn relay(
        &self,
        _secret: &SecretKey,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.relay_sync()))
    }

    fn account_register(
        &self,
        username: &str,
        password: &str,
        registration_code: &str,
    ) -> Pin<Box<dyn Future<Output = Result<AccountAuthReply, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.account_register_sync(
            username,
            password,
            registration_code,
        )))
    }

    fn account_login(
        &self,
        username: &str,
        password: &str,
    ) -> Pin<Box<dyn Future<Output = Result<AccountAuthReply, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(
            self.account_login_sync(username, password),
        ))
    }

    fn account_logout(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.account_logout_sync(token)))
    }

    fn account_devices(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<DeviceRow>, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.account_devices_sync(token)))
    }

    fn account_bind_device(
        &self,
        secret: &SecretKey,
        token: &str,
        req: &AccountBindDeviceRequest,
    ) -> Pin<Box<dyn Future<Output = Result<DeviceRow, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(
            self.account_bind_device_sync(secret, token, req),
        ))
    }

    fn account_unbind_device(
        &self,
        token: &str,
        short_id: &str,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(
            self.account_unbind_device_sync(token, short_id),
        ))
    }

    fn account_update_device_meta(
        &self,
        token: &str,
        short_id: &str,
        req: &AccountDeviceMetaRequest,
    ) -> Pin<Box<dyn Future<Output = Result<DeviceRow, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(
            self.account_update_device_meta_sync(token, short_id, req),
        ))
    }

    fn create_share(
        &self,
        secret: &SecretKey,
        req: &CreateShareRequest,
    ) -> Pin<Box<dyn Future<Output = Result<CreateShareReply, DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.create_share_sync(secret, req)))
    }

    fn revoke_share(
        &self,
        secret: &SecretKey,
        req: &RevokeShareRequest,
    ) -> Pin<Box<dyn Future<Output = Result<(), DirectoryError>> + Send + '_>> {
        Box::pin(std::future::ready(self.revoke_share_sync(secret, req)))
    }
}
