//! iroh endpoint construction: relay choice, bind address and accept state.

use std::{net::SocketAddr, str::FromStr, sync::Arc, time::Duration};

use noq_proto::congestion::{Bbr3Config, ControllerFactory, CubicConfig};
use noq_proto::{AckFrequencyConfig, VarInt};

use iroh::endpoint::{Builder, IdleTimeout, QuicTransportConfig, presets};
use iroh::{Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey};

use crate::protocol::ALPN;
use crate::transport::cc_delay::DelayConfig;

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

/// Which congestion controller the endpoint's connections use.
///
/// CUBIC is iroh's default. It takes every lost packet for congestion, so
/// on a path with random loss it collapses: with 2 % loss and a 30 ms
/// round trip a bulk stream gets about 5 Mbit/s (plan C's measurements).
/// BBR3 estimates the path's bandwidth instead and gets about 42 Mbit/s
/// there; on a rate-capped path both fill the link and BBR3 queues less.
/// The third choice `Delay` is [`super::cc_delay`]'s delay-based
/// controller; the default stays CUBIC.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CongestionControl {
    #[default]
    Cubic,
    Bbr3,
    Delay,
}

impl CongestionControl {
    /// The controller factory of this choice. `Delay` is
    /// [`super::cc_delay`]'s delay-based controller; the default remains
    /// CUBIC.
    fn factory(self) -> Arc<dyn ControllerFactory + Send + Sync + 'static> {
        match self {
            Self::Cubic => Arc::new(CubicConfig::default()),
            Self::Bbr3 => Arc::new(Bbr3Config::default()),
            Self::Delay => Arc::new(DelayConfig::default()),
        }
    }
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
    /// The congestion controller of this endpoint's connections. The
    /// default is iroh's own choice.
    pub cc: CongestionControl,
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
    let transport = transport_config(cfg)?;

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

    builder = configure_relay(builder, &cfg.relay)?;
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

/// Applies `relay`'s relay-map and address-lookup choice to the builder —
/// the branch `build_endpoint` runs. `Custom` gets exactly the given relay
/// and *no* address lookup (ruling R-2A-7): a self-hosted deployment's
/// addresses only ever enter its own directory, never n0's pkarr/DNS.
/// `Default` keeps the N0 preset untouched — the public relays and their
/// lookups, the ticket flow's behaviour unchanged. `Disabled` has neither a
/// relay nor a lookup: direct connections only, the loopback-test shape.
fn configure_relay(builder: Builder, relay: &RelayOpt) -> Result<Builder, TransportError> {
    Ok(match relay {
        RelayOpt::Default => builder,
        RelayOpt::Custom(url) => {
            let url =
                RelayUrl::from_str(url).map_err(|e| TransportError::RelayUrl(e.to_string()))?;
            builder
                .relay_mode(RelayMode::custom([url]))
                .clear_address_lookup()
        }
        RelayOpt::Disabled => builder
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup(),
    })
}

/// The transport settings of every endpoint the product builds: iroh's
/// defaults, the two values of design 7.2, and the configured congestion
/// controller. `yq_core::testutil` builds the endpoints of an impaired
/// link with the same function.
pub(crate) fn transport_config(
    cfg: &EndpointConfig,
) -> Result<QuicTransportConfig, TransportError> {
    let idle = IdleTimeout::try_from(Duration::from_secs(30))
        .map_err(|e| TransportError::Iroh(e.to_string()))?;
    Ok(QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(5))
        .max_idle_timeout(Some(idle))
        // Eight stripes per video frame amplify uni-stream slot pressure
        // (plan 3B); the grant is fixed per endpoint ahead of feature
        // negotiation. Per-stream receive buffers still grow only with data
        // that actually arrives.
        .max_concurrent_uni_streams(VarInt::from_u32(256))
        // Recovery knobs (design 7.11's weak-net goal; brief §3.6.4): ask the
        // peer to acknowledge every ack-eliciting packet at once — both ends
        // are our builds — and start the RTT estimate at 100 ms instead of
        // the 333 ms default, so a hole is repaired after closer to one round
        // trip. The milliseconds this saves are recorded, never claimed
        // (docs/bench/phase3-results.md). noq ignores the ACK-frequency
        // config when the peer does not support the extension
        // (iroh endpoint/quic.rs:344-349), so an older peer is unaffected.
        .ack_frequency_config(Some({
            // A literal `VarInt(0)` does not compile (the field is
            // `pub(crate)`, E0423) and the setter returns `&mut Self`
            // (it cannot sit inside `Some` directly) — a let block with
            // the pub const constructor `VarInt::from_u32`
            // (varint.rs:27-29).
            let mut ack = AckFrequencyConfig::default();
            ack.ack_eliciting_threshold(VarInt::from_u32(0)); // 0 = ack every packet at once
            ack
        }))
        .initial_rtt(Duration::from_millis(100))
        .congestion_controller_factory(cfg.cc.factory())
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `RelayOpt::Custom` clears the N0 address lookup (ruling R-2A-7):
    /// after `EndpointConfig` goes through the relay branch
    /// `build_endpoint` runs, the bound endpoint's lookup set is empty —
    /// a self-hosted deployment's addresses only ever enter its own
    /// directory, never n0's pkarr/DNS. The relay URL stays on loopback
    /// (a port nothing listens on), so the background relay attempts
    /// never leave the machine; no `online()` wait is involved.
    #[tokio::test]
    async fn a_custom_relay_clears_the_n0_lookup() {
        let builder = Endpoint::builder(presets::N0)
            .bind_addr(
                "127.0.0.1:0"
                    .parse::<std::net::SocketAddr>()
                    .expect("test: bind addr"),
            )
            .expect("test: bind_addr failed");
        let builder = configure_relay(builder, &RelayOpt::Custom("https://127.0.0.1:1".into()))
            .expect("test: configuring the custom relay failed");
        let endpoint = builder.bind().await.expect("test: binding failed");
        let lookups = endpoint
            .address_lookup()
            .expect("test: the endpoint closed early");
        assert!(
            lookups.is_empty(),
            "a custom relay must clear the N0 address lookup"
        );
    }
}
