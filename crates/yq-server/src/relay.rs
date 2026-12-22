//! The embedded iroh relay: a plain-HTTP relay in the same process as the
//! directory API (design 7.8's single binary). The relay never sees session
//! content — it forwards end-to-end encrypted QUIC bytes or assists hole
//! punching. In v1 it serves plain HTTP on a loopback or private bind for
//! the operator's reverse proxy to terminate TLS on, and opens no QUIC
//! listener: a QUIC relay must carry a TLS certificate, which stays with
//! deployments that own their TLS.

use std::net::{Ipv4Addr, SocketAddr};

use iroh::RelayUrl;
use iroh_relay::protos::handshake::RelayUrls;

use crate::api::ServerError;

/// The relay's HTTP bind when [`RelayOpts::http_bind`] is `None`.
const DEFAULT_HTTP_BIND: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8711);

/// The embedded relay's options.
pub struct RelayOpts {
    /// The relay's HTTP bind; `None` defaults to `0.0.0.0:8711`.
    pub http_bind: Option<SocketAddr>,
    /// The QUIC relay's bind. Default `None`: a plain-HTTP deployment opens
    /// no QUIC relay — a QUIC relay must carry a TLS certificate
    /// (`Server::spawn` answers `TlsNotConfigured` for a certificate-less
    /// `QuicConfig`), which stays with deployments that terminate TLS at
    /// their own reverse proxy.
    pub quic_bind: Option<SocketAddr>,
    /// The host name announced to devices. `None` = the relay address is
    /// built from each request's Host header (loopback and testing).
    pub public_host: Option<String>,
}

/// A running embedded relay.
pub struct RelayHandle {
    /// The relay address handed out to devices: `http://<host>:<port>`.
    /// `None` when no public host is configured — the directory then builds
    /// the address from each request's Host header.
    pub relay_url: Option<String>,
    server: iroh_relay::server::Server,
}

impl RelayHandle {
    /// The relay HTTP listener's real port, for the directory to answer from
    /// the request's Host header when no public host is configured.
    pub(crate) fn http_port(&self) -> Option<u16> {
        self.server.http_addr().map(|addr| addr.port())
    }
}

/// Spawns the embedded relay with the given options. Dropping the returned
/// [`RelayHandle`] stops the relay (`Server`'s documented drop behavior).
pub async fn spawn_relay(opts: RelayOpts) -> Result<RelayHandle, ServerError> {
    let http_bind = opts.http_bind.unwrap_or(DEFAULT_HTTP_BIND);
    // Bind the listener up front: an OS-assigned port must be known before
    // spawn so the announced URLs carry the real port — `RelayConfig`'s
    // pre-bound listener exists for exactly this.
    let listener = std::net::TcpListener::bind(http_bind).map_err(|error| {
        ServerError::Relay(format!("bind relay http listener on {http_bind}: {error}"))
    })?;
    let bind_addr = listener
        .local_addr()
        .map_err(|error| ServerError::Relay(format!("relay listener address: {error}")))?;
    let mut relay_config = iroh_relay::server::RelayConfig::from_http_listener(listener)
        .map_err(|error| ServerError::Relay(format!("relay config: {error}")))?;
    // The announced host; blank counts as unset (an unset compose variable
    // arrives as an empty value).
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
    // `ServerConfig` is `#[non_exhaustive]`: a struct expression (including
    // `..Default::default()`) does not compile outside the defining crate
    // (E0639) — build the default and assign field by field. `RelayConfig`
    // from the pre-bound listener keeps its defaults: default `Limits`,
    // `AllowAll` access — admission on a self-hosted server rests on "only
    // registered devices can query the directory"; the relay itself forwards
    // encrypted packets and adds no admission of its own.
    let mut config = iroh_relay::server::ServerConfig::default();
    config.relay = Some(relay_config);
    config.quic = opts.quic_bind.map(iroh_relay::server::QuicConfig::new);
    let server = iroh_relay::server::Server::spawn(config)
        .await
        .map_err(|error| ServerError::Relay(format!("spawn relay: {error}")))?;
    let relay_url = public_host.map(|host| format!("http://{host}:{}", bind_addr.port()));
    Ok(RelayHandle { relay_url, server })
}
