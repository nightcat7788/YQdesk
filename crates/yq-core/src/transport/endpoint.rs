//! iroh endpoint construction: relay choice, bind address and accept state.

use std::{net::SocketAddr, str::FromStr, time::Duration};

use iroh::endpoint::{IdleTimeout, QuicTransportConfig, presets};
use iroh::{Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey};

use crate::protocol::ALPN;

/// How long `build_endpoint` waits for a relayed endpoint to come online.
pub const ONLINE_TIMEOUT: Duration = Duration::from_secs(10);

/// Which relays the endpoint may use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RelayOpt {
    /// No relays and no address lookup services: direct connections only.
    #[default]
    Disabled,
    /// N0 public relays plus the n0 DNS address lookup (`presets::N0`).
    Default,
    /// Use exactly the given relay URL as the only relay.
    Custom(String),
}

/// Configuration for building an endpoint.
#[derive(Debug, Clone, Default)]
pub struct EndpointConfig {
    /// Which relays to use. Defaults to [`RelayOpt::Disabled`].
    pub relay: RelayOpt,
    /// Local bind address; `None` binds `0.0.0.0:0`.
    pub bind: Option<SocketAddr>,
    /// Register the YQdesk ALPN so the endpoint can accept inbound connections.
    pub accept: bool,
    /// Node identity to reuse across restarts (see [`super::keys`]). `None`
    /// (the default) keeps the old behaviour: a fresh key, and with it a
    /// fresh node id, every run.
    pub secret_key: Option<SecretKey>,
}

/// A bound endpoint together with its reported address.
#[derive(Debug, Clone)]
pub struct NodeEndpoint {
    /// The bound endpoint.
    pub endpoint: Endpoint,
    /// The endpoint's own address, as reported after binding.
    pub addr: EndpointAddr,
}

/// Errors from endpoint construction.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("invalid bind address {0:?}")]
    Bind(String),
    #[error("invalid relay url: {0}")]
    RelayUrl(String),
    #[error("iroh: {0}")]
    Iroh(String),
    #[error("the endpoint did not come online within {ONLINE_TIMEOUT:?}")]
    Offline,
}

/// Builds and binds an iroh endpoint per `cfg`.
///
/// Transport settings keep iroh's defaults except the two from design doc
/// 7.2: keep-alive every 5 s, idle timeout 30 s. When a relay is configured,
/// the call waits up to [`ONLINE_TIMEOUT`] for the endpoint to come online.
pub async fn build_endpoint(cfg: &EndpointConfig) -> Result<NodeEndpoint, TransportError> {
    let transport = QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(5))
        .max_idle_timeout(Some(
            IdleTimeout::try_from(Duration::from_secs(30))
                .map_err(|e| TransportError::Iroh(e.to_string()))?,
        ))
        .build();

    let bind = cfg
        .bind
        .unwrap_or(SocketAddr::new(std::net::Ipv4Addr::UNSPECIFIED.into(), 0));
    let mut builder = Endpoint::builder(presets::N0)
        .transport_config(transport)
        .bind_addr(bind)
        .map_err(|e| TransportError::Bind(e.to_string()))?;
    if let Some(key) = &cfg.secret_key {
        builder = builder.secret_key(key.clone());
    }

    builder = match &cfg.relay {
        RelayOpt::Default => builder,
        RelayOpt::Custom(url) => {
            let url =
                RelayUrl::from_str(url).map_err(|e| TransportError::RelayUrl(e.to_string()))?;
            builder.relay_mode(RelayMode::custom([url]))
        }
        RelayOpt::Disabled => builder
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup(),
    };
    if cfg.accept {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }

    let endpoint = builder
        .bind()
        .await
        .map_err(|e| TransportError::Iroh(e.to_string()))?;

    if cfg.relay != RelayOpt::Disabled {
        tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online())
            .await
            .map_err(|_| TransportError::Offline)?;
    }

    let addr = endpoint.addr();
    Ok(NodeEndpoint { endpoint, addr })
}
