//! iroh endpoint construction: relay choice, bind address and accept state.

use std::{net::SocketAddr, str::FromStr, sync::Arc, time::Duration};

use noq_proto::congestion::{Bbr3Config, ControllerFactory, CubicConfig};
use noq_proto::{AckFrequencyConfig, VarInt};

use iroh::endpoint::{Builder, IdleTimeout, QuicTransportConfig, presets};
use iroh::{Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey};

use crate::protocol::ALPN;
use crate::transport::cc_delay::DelayConfig;

mod restricted;
pub use restricted::build_restricted_endpoint;

/// How long `build_endpoint` waits for a relayed endpoint to come online.
pub const ONLINE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum UDP payload size QUIC PMTUD will probe up to, preventing IP
/// fragmentation black holes across PPPoE, WireGuard/VPN, IPv6-in-IPv4 tunnels,
/// and cloud relay paths.
pub const QUIC_MTU_UPPER_BOUND: u16 = 1380;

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
    /// Prefer the given self-hosted relay URL while keeping N0 public relays
    /// in the same [`iroh::RelayMap`] as a hot standby fallback.
    CustomWithFallback(String),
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
    /// Interactive desktop endpoints share this policy with the synthetic
    /// HD regression. Other QUIC users keep their own controller selection.
    pub const DESKTOP: Self = Self::Cubic;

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

    if cfg.relay != RelayOpt::Disabled
        && tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online())
            .await
            .is_err()
    {
        endpoint.close().await;
        return Err(TransportError::Offline);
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
        RelayOpt::CustomWithFallback(url) => {
            let custom_url =
                RelayUrl::from_str(url).map_err(|e| TransportError::RelayUrl(e.to_string()))?;
            // Put the self-hosted relay and N0 public relays in one RelayMap
            // with QAD disabled so iroh's net_report probes all candidates
            // (including plain-HTTP self-hosted relays without UDP 7842 QAD)
            // on HTTP/HTTPS `/relay/probe` latency, preferring the faster
            // self-hosted relay while keeping N0 public relays as hot standby.
            let fallback_urls = iroh::endpoint::default_relay_mode()
                .relay_map()
                .urls::<Vec<_>>();
            let map = iroh::RelayMap::from_iter(
                std::iter::once(custom_url)
                    .chain(fallback_urls)
                    .map(|u| iroh::RelayConfig::new(u, None)),
            );
            builder.relay_mode(RelayMode::Custom(map))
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
    let mut mtu = iroh::endpoint::MtuDiscoveryConfig::default();
    mtu.upper_bound(QUIC_MTU_UPPER_BOUND);
    Ok(QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(5))
        .max_idle_timeout(Some(idle))
        .mtu_discovery_config(Some(mtu))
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
            // Keep the per-packet ACK request and cap the delay the peer
            // can add to loss probes when a small flight ends in a hole.
            ack.max_ack_delay(Some(Duration::from_millis(2)));
            ack.ack_eliciting_threshold(VarInt::from_u32(0)); // 0 = ack every packet at once
            ack
        }))
        .initial_rtt(Duration::from_millis(100))
        // A burst can span eight interleaved stripes. On jittery paths a
        // short RTT sample and a few out-of-order ACKs can otherwise trigger
        // redundant retransmissions and repeated congestion window cuts.
        // This tunes QUIC loss inference, not the deadlines for video frames.
        .packet_threshold(8)
        .time_threshold(1.5)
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

    #[tokio::test]
    async fn custom_with_fallback_merges_custom_and_n0_relays_and_keeps_lookups() {
        let custom = "http://127.0.0.1:18711/";
        let builder = Endpoint::builder(presets::N0)
            .bind_addr("127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap())
            .unwrap();
        let builder =
            configure_relay(builder, &RelayOpt::CustomWithFallback(custom.into())).unwrap();
        let endpoint = builder
            .bind()
            .await
            .expect("bind succeeds without waiting online");
        let lookups = endpoint.address_lookup().expect("endpoint open");
        assert!(
            !lookups.is_empty(),
            "CustomWithFallback preserves ticket/N0 address lookups"
        );
        endpoint.close().await;

        let bad = configure_relay(
            Endpoint::builder(presets::N0),
            &RelayOpt::CustomWithFallback("not a valid url".into()),
        );
        assert!(matches!(bad, Err(TransportError::RelayUrl(_))));
        assert_eq!(QUIC_MTU_UPPER_BOUND, 1380);
    }

    #[tokio::test(start_paused = true)]
    async fn offline_relay_timeout_closes_endpoint_cleanly_before_returning_err() {
        let cfg = EndpointConfig {
            relay: RelayOpt::Custom("http://127.0.0.1:1".into()),
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: false,
            secret_key: None,
            cc: CongestionControl::Bbr3,
        };
        let res = build_endpoint(&cfg).await;
        assert!(matches!(res, Err(TransportError::Offline)));
    }
}
