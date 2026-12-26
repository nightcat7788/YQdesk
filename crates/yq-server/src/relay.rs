//! The embedded iroh relay: a plain-HTTP relay in the same process as the
//! directory API (design 7.8's single binary). The relay never sees session
//! content — it forwards end-to-end encrypted QUIC bytes or assists hole
//! punching. When `--restrict-relay` (`RelayOpts::restrict_relay`) is enabled,
//! relay connection admission is restricted to registered devices in SQLite
//! plus active local Web Portal gateway session keys.

use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

use iroh::RelayUrl;
use iroh_relay::protos::handshake::RelayUrls;
use iroh_relay::server::{Access, AccessControl, ClientRequest};

use crate::api::ServerError;
use crate::db::Db;

/// The relay's HTTP bind when [`RelayOpts::http_bind`] is `None`.
const DEFAULT_HTTP_BIND: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8711);

/// Dynamic allowlist of ephemeral local Web Portal gateway `EndpointId`s so
/// `--restrict-relay` admits in-process browser remote-control sessions.
#[derive(Clone, Debug, Default)]
pub struct RelayAdmission {
    ephemeral_keys: Arc<Mutex<HashSet<[u8; 32]>>>,
}

impl RelayAdmission {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a temporary Web gateway public key until the returned RAII
    /// guard is dropped.
    pub fn register_ephemeral(&self, public_key: [u8; 32]) -> EphemeralRelayKeyGuard {
        self.ephemeral_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(public_key);
        EphemeralRelayKeyGuard {
            ephemeral_keys: Arc::clone(&self.ephemeral_keys),
            public_key,
        }
    }

    pub fn contains_ephemeral(&self, public_key: &[u8; 32]) -> bool {
        self.ephemeral_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(public_key)
    }
}

/// RAII guard removing a temporary Web gateway public key when its session ends.
pub struct EphemeralRelayKeyGuard {
    ephemeral_keys: Arc<Mutex<HashSet<[u8; 32]>>>,
    public_key: [u8; 32],
}

impl Drop for EphemeralRelayKeyGuard {
    fn drop(&mut self) {
        self.ephemeral_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.public_key);
    }
}

struct RestrictedRelayAccess {
    db: Option<Arc<Db>>,
    admission: RelayAdmission,
}

impl std::fmt::Debug for RestrictedRelayAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestrictedRelayAccess")
            .field("has_db", &self.db.is_some())
            .finish()
    }
}

impl AccessControl for RestrictedRelayAccess {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        let key_bytes = *request.endpoint_id().as_bytes();
        if self.admission.contains_ephemeral(&key_bytes) {
            return Access::Allow;
        }
        if let Some(db) = &self.db {
            let db = Arc::clone(db);
            let admitted = tokio::task::spawn_blocking(move || {
                db.device_by_key(&key_bytes).map(|r| r.is_some())
            })
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false);
            if admitted {
                return Access::Allow;
            }
        }
        Access::Deny {
            reason: Some("relay restricted to registered devices".to_owned()),
        }
    }
}

/// The embedded relay's options.
#[derive(Default)]
pub struct RelayOpts {
    /// The relay's HTTP bind; `None` defaults to `0.0.0.0:8711`.
    pub http_bind: Option<SocketAddr>,
    /// The QUIC relay's bind. Default `None`.
    pub quic_bind: Option<SocketAddr>,
    /// The host name announced to devices. `None` = built from each request's
    /// Host header.
    pub public_host: Option<String>,
    /// When `true`, restricts relay admission so only registered devices in
    /// `Db` and active local Web Portal gateway endpoints may connect.
    /// Defaults to `false` for backward compatibility.
    pub restrict_relay: bool,
}

/// A running embedded relay.
pub struct RelayHandle {
    /// The relay address handed out to devices: `http://<host>:<port>`.
    pub relay_url: Option<String>,
    server: iroh_relay::server::Server,
}

impl RelayHandle {
    /// The relay HTTP listener's real port.
    pub(crate) fn http_port(&self) -> Option<u16> {
        self.server.http_addr().map(|addr| addr.port())
    }
}

/// Spawns the embedded relay with the given options.
pub async fn spawn_relay(opts: RelayOpts) -> Result<RelayHandle, ServerError> {
    spawn_relay_with_context(opts, None, RelayAdmission::new()).await
}

pub(crate) async fn spawn_relay_with_context(
    opts: RelayOpts,
    db: Option<Arc<Db>>,
    admission: RelayAdmission,
) -> Result<RelayHandle, ServerError> {
    let http_bind = opts.http_bind.unwrap_or(DEFAULT_HTTP_BIND);
    let listener = std::net::TcpListener::bind(http_bind).map_err(|error| {
        ServerError::Relay(format!("bind relay http listener on {http_bind}: {error}"))
    })?;
    let bind_addr = listener
        .local_addr()
        .map_err(|error| ServerError::Relay(format!("relay listener address: {error}")))?;
    let mut relay_config = iroh_relay::server::RelayConfig::from_http_listener(listener)
        .map_err(|error| ServerError::Relay(format!("relay config: {error}")))?;
    if opts.restrict_relay {
        relay_config.access = Arc::new(RestrictedRelayAccess { db, admission });
    }
    let public_host = opts
        .public_host
        .as_deref()
        .map(str::trim)
        .filter(|host| !host.is_empty());
    if let Some(host) = public_host {
        let url: RelayUrl = format!("http://{host}:{}", bind_addr.port())
            .parse()
            .map_err(|error| ServerError::Relay(format!("relay url: {error}")))?;
        relay_config.relay_urls = Some(
            RelayUrls::new([url])
                .map_err(|error| ServerError::Relay(format!("relay urls: {error}")))?,
        );
    }
    let mut config = iroh_relay::server::ServerConfig::default();
    config.relay = Some(relay_config);
    config.quic = opts.quic_bind.map(iroh_relay::server::QuicConfig::new);
    let server = iroh_relay::server::Server::spawn(config)
        .await
        .map_err(|error| ServerError::Relay(format!("spawn relay: {error}")))?;
    let relay_url = public_host.map(|host| format!("http://{host}:{}", bind_addr.port()));
    Ok(RelayHandle { relay_url, server })
}
