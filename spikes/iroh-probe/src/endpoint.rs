//! Endpoint construction for the iroh probe: relay options, transport
//! windows, and the shared probe defaults.

use std::str::FromStr;

use iroh::endpoint::{Connection, QuicTransportConfig, VarInt, presets};
use iroh::{Endpoint, RelayMode, RelayUrl};

/// The ALPN protocol the probe speaks. The host registers it when listening;
/// the controller hands it to `Endpoint::connect`.
pub const ALPN: &[u8] = b"/yq-probe/1";

/// Relay configuration choice for the probe, as selectable on the command
/// line: `--relay default|disabled|<url>`.
#[derive(Debug, Clone)]
pub enum RelayOpt {
    /// N0 public relays plus the n0 DNS address lookup (`presets::N0`).
    Default,
    /// N0 defaults, but with the given relay URL as the only relay.
    Custom(String),
    /// No relays and no address lookup services: direct connections only.
    Disabled,
}

impl FromStr for RelayOpt {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "default" => Ok(Self::Default),
            "disabled" => Ok(Self::Disabled),
            url => Ok(Self::Custom(url.to_string())),
        }
    }
}

impl RelayOpt {
    /// Stable label for report notes.
    pub fn as_label(&self) -> String {
        match self {
            Self::Default => "default".to_string(),
            Self::Custom(url) => format!("custom:{url}"),
            Self::Disabled => "disabled".to_string(),
        }
    }
}

/// An endpoint owned by one probe process role (host or controller).
#[derive(Debug, Clone)]
pub struct ProbeEndpoint {
    pub endpoint: Endpoint,
}

/// Whether the connection's currently selected path is a relay path.
/// `None` when no path is selected right now (e.g. mid-migration).
///
/// `Connection::paths()` is a snapshot: during a run it can change (network
/// switch, path upgrade), so callers that care about the *final* path must
/// re-sample at the end of the run, not just at dial time.
pub fn selected_path_is_relay(conn: &Connection) -> Option<bool> {
    conn.paths()
        .iter()
        .find(|p| p.is_selected())
        .map(|p| p.is_relay())
}

/// Report-note label for [`selected_path_is_relay`]'s answer: "relay",
/// "direct", or "none" (no selected path at sampling time).
pub fn path_relay_label(selected_is_relay: Option<bool>) -> &'static str {
    match selected_is_relay {
        Some(true) => "relay",
        Some(false) => "direct",
        None => "none",
    }
}

/// Transport-window overrides for one probe process. `None` keeps the probe
/// default. Values are megabytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct TransportWindows {
    /// Connection-level receive window (`QuicTransportConfig::receive_window`).
    pub recv_window_mb: Option<u32>,
    /// Per-stream receive window (`QuicTransportConfig::stream_receive_window`).
    pub stream_window_mb: Option<u32>,
    /// Concurrent unidirectional stream limit
    /// (`QuicTransportConfig::max_concurrent_uni_streams`).
    pub max_streams: Option<u32>,
}

/// Builds the probe's QUIC transport config. The default per-stream receive
/// window is deliberately small (64 KiB, versus iroh's ~1.2 MiB QUIC default):
/// the stream-stop isolation test relies on a sender not being able to
/// complete a 100 KiB echo while the receiver refuses to read, which needs the
/// receive window to be smaller than the test payload.
pub fn build_transport(windows: TransportWindows) -> QuicTransportConfig {
    const DEFAULT_STREAM_WINDOW_KB: u32 = 64;
    let mb_to_varint = |mb: u32| VarInt::from(mb.saturating_mul(1024 * 1024));

    let mut builder = QuicTransportConfig::builder()
        .stream_receive_window(VarInt::from(DEFAULT_STREAM_WINDOW_KB * 1024));
    if let Some(mb) = windows.stream_window_mb {
        builder = builder.stream_receive_window(mb_to_varint(mb));
    }
    if let Some(mb) = windows.recv_window_mb {
        builder = builder.receive_window(mb_to_varint(mb));
    }
    if let Some(n) = windows.max_streams {
        builder = builder.max_concurrent_uni_streams(VarInt::from(n));
    }
    builder.build()
}

/// Builds a probe endpoint with the probe-default transport windows.
pub async fn build_endpoint(relay: RelayOpt, listen: bool) -> Result<ProbeEndpoint, String> {
    build_endpoint_opts(relay, listen, TransportWindows::default()).await
}

/// Builds a probe endpoint with explicit transport windows.
///
/// `listen=true` hands `ALPN` to the builder so the endpoint can accept
/// inbound connections for the probe protocol. `RelayOpt::Disabled` disables
/// relays and clears every address lookup service, so the endpoint never
/// touches the network to advertise or resolve addresses.
pub async fn build_endpoint_opts(
    relay: RelayOpt,
    listen: bool,
    windows: TransportWindows,
) -> Result<ProbeEndpoint, String> {
    build_endpoint_on(relay, listen, windows, None).await
}

/// Like [`build_endpoint_opts`], but with an explicit bind address (e.g.
/// `"127.0.0.1:0"` for true loopback). `None` binds all IPv4 interfaces on a
/// random port, which makes the reported address the machine's LAN IP.
pub async fn build_endpoint_on(
    relay: RelayOpt,
    listen: bool,
    windows: TransportWindows,
    bind_addr: Option<&str>,
) -> Result<ProbeEndpoint, String> {
    let bind = bind_addr.unwrap_or("0.0.0.0:0");
    let mut builder = Endpoint::builder(presets::N0)
        .transport_config(build_transport(windows))
        .bind_addr(bind)
        .map_err(|e| format!("invalid bind address: {e}"))?;
    builder = match relay {
        RelayOpt::Default => builder,
        RelayOpt::Custom(url) => {
            let url = RelayUrl::from_str(&url).map_err(|e| format!("invalid relay url: {e}"))?;
            builder.relay_mode(RelayMode::custom([url]))
        }
        RelayOpt::Disabled => builder
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup(),
    };
    if listen {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    let endpoint = builder
        .bind()
        .await
        .map_err(|e| format!("endpoint bind failed: {e}"))?;
    Ok(ProbeEndpoint { endpoint })
}

#[cfg(test)]
mod tests {
    use super::path_relay_label;

    #[test]
    fn path_label_covers_all_answers() {
        assert_eq!(path_relay_label(Some(true)), "relay");
        assert_eq!(path_relay_label(Some(false)), "direct");
        assert_eq!(path_relay_label(None), "none");
    }
}
