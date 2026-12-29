//! Fine-grained network route classification for live `iroh` QUIC paths.
//!
//! The selected address identifies the transport. A GNB overlay additionally
//! requires current evidence tying this session's peer to that address.
//! - `Lan` (`"lan"`): local private/link-local IPv4 or ULA/link-local IPv6
//! - `Gnb` (`"gnb"`): verified OpenGNB virtual address, including custom subnets
//! - `P2p` (`"p2p"`): direct public IPv4 or global unicast IPv6
//! - `SelfRelay` (`"self_relay"`): self-hosted `yq-server` relay (`:8711`)
//! - `PublicRelay` (`"public_relay"`): n0 public fallback relay (`.iroh.link` / `.n0.computer`)

use std::net::IpAddr;

use iroh::TransportAddr;

/// OpenGNB overlay virtual subnet prefix (`10.199.0.0/16`).
pub const GNB_VIRTUAL_PREFIX_A: u8 = 10;
pub const GNB_VIRTUAL_PREFIX_B: u8 = 199;

/// Exact operational path category observed on an active `iroh` session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RouteKind {
    Lan,
    Gnb,
    P2p,
    SelfRelay,
    PublicRelay,
    #[default]
    Unknown,
}

impl RouteKind {
    /// Canonical wire/snapshot identifier sent across FFI to Flutter HUD.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::Gnb => "gnb",
            Self::P2p => "p2p",
            Self::SelfRelay => "self_relay",
            Self::PublicRelay => "public_relay",
            Self::Unknown => "unknown",
        }
    }

    /// Whether traffic is currently traversing a relay hop.
    pub const fn is_relay(self) -> bool {
        matches!(self, Self::SelfRelay | Self::PublicRelay)
    }

    /// Concise Chinese HUD label.
    pub const fn hud_label(self) -> &'static str {
        match self {
            Self::Lan => "LAN 直连",
            Self::Gnb => "GNB 内网",
            Self::P2p => "P2P 直连",
            Self::SelfRelay => "自建中继",
            Self::PublicRelay => "公共中继",
            Self::Unknown => "正在确认线路",
        }
    }
}

/// Transport observations from one path list. An unselected candidate has
/// neither an active route nor an address to use for peer verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectedRoute {
    pub kind: RouteKind,
    pub remote_ip: Option<IpAddr>,
}

impl SelectedRoute {
    pub(super) fn from_path(
        selected: bool,
        addr: &TransportAddr,
        custom_relay_host: Option<&str>,
    ) -> Option<Self> {
        selected.then(|| Self {
            kind: classify_transport_addr(addr, custom_relay_host),
            remote_ip: match addr {
                TransportAddr::Ip(socket) => Some(socket.ip().to_canonical()),
                _ => None,
            },
        })
    }

    /// Only check an actual IP path. A recent overlay probe must never
    /// override a selected relay or an interval with no selected path.
    pub fn with_gnb_peer(self, verified: impl FnOnce(IpAddr) -> bool) -> RouteKind {
        if matches!(self.kind, RouteKind::Lan | RouteKind::P2p)
            && self.remote_ip.is_some_and(verified)
        {
            RouteKind::Gnb
        } else {
            self.kind
        }
    }
}

/// Default overlay subnet hint for address filtering. The prefix alone
/// does not identify the network carrying a live session.
pub fn is_gnb_virtual_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            a == GNB_VIRTUAL_PREFIX_A && b == GNB_VIRTUAL_PREFIX_B
        }
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .is_some_and(|v4| is_gnb_virtual_ip(IpAddr::V4(v4))),
    }
}

/// Returns `true` for local/private/loopback/link-local IPv4 or
/// loopback/ULA (`fc00::/7`)/link-local (`fe80::/10`) IPv6 addresses.
pub fn is_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_lan_ip(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            v6.is_loopback() || is_ula || is_link_local
        }
    }
}

/// Returns `true` if `host` belongs to n0's public iroh relay fleet.
pub fn is_public_n0_relay_host(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    h == "iroh.link"
        || h.ends_with(".iroh.link")
        || h == "n0.computer"
        || h.ends_with(".n0.computer")
}

/// Base classification, before applying [`SelectedRoute::with_gnb_peer`].
pub fn classify_transport_addr(addr: &TransportAddr, custom_relay_host: Option<&str>) -> RouteKind {
    match addr {
        TransportAddr::Ip(sock) => {
            let ip = sock.ip();
            if is_lan_ip(ip) {
                RouteKind::Lan
            } else {
                RouteKind::P2p
            }
        }
        TransportAddr::Relay(url) => {
            let host = url.host_str().unwrap_or_default().trim();
            if let Some(custom) = custom_relay_host.map(str::trim).filter(|s| !s.is_empty())
                && host.eq_ignore_ascii_case(custom)
            {
                return RouteKind::SelfRelay;
            }
            if is_public_n0_relay_host(host) {
                RouteKind::PublicRelay
            } else {
                RouteKind::SelfRelay
            }
        }
        _ => RouteKind::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::RelayUrl;
    use std::net::SocketAddr;
    use std::str::FromStr;

    #[test]
    fn gnb_requires_evidence_for_the_selected_ip_on_default_and_custom_networks() {
        for (socket, expected) in [
            ("10.199.0.2:54321", "10.199.0.2"),
            ("[::ffff:10.199.0.2]:54321", "10.199.0.2"),
            ("172.25.4.9:54321", "172.25.4.9"),
        ] {
            let addr = TransportAddr::Ip(socket.parse().unwrap());
            let selected = SelectedRoute::from_path(true, &addr, None).unwrap();
            assert_eq!(selected.kind, RouteKind::Lan);
            assert_eq!(selected.with_gnb_peer(|_| false), RouteKind::Lan);
            assert_eq!(
                selected.with_gnb_peer(|ip| ip == expected.parse::<IpAddr>().unwrap()),
                RouteKind::Gnb
            );
        }
        assert_eq!(RouteKind::Gnb.as_str(), "gnb");
        assert!(!RouteKind::Gnb.is_relay());
    }

    #[test]
    fn unselected_candidates_never_supply_an_ip_or_override_a_relay() {
        let candidate = TransportAddr::Ip("10.199.0.2:54321".parse().unwrap());
        let relay = TransportAddr::Relay("https://a.iroh.link".parse().unwrap());
        let choose = |relay_selected| {
            [(false, &candidate), (relay_selected, &relay)]
                .into_iter()
                .find_map(|(selected, addr)| SelectedRoute::from_path(selected, addr, None))
                .unwrap_or_default()
        };
        let unknown = choose(false);
        assert_eq!(unknown.kind.as_str(), "unknown");
        assert_eq!(unknown.remote_ip, None);
        assert_eq!(unknown.with_gnb_peer(|_| panic!()), RouteKind::Unknown);
        let via_relay = choose(true);
        assert_eq!(via_relay.remote_ip, None);
        assert_eq!(
            via_relay.with_gnb_peer(|_| panic!()),
            RouteKind::PublicRelay
        );
    }

    #[test]
    fn classifies_lan_p2p_and_both_relay_kinds() {
        let lan_v4 = TransportAddr::Ip(SocketAddr::from_str("192.168.1.15:48710").unwrap());
        let lan_v6 = TransportAddr::Ip(SocketAddr::from_str("[fe80::1]:48710").unwrap());
        let ula_v6 = TransportAddr::Ip(SocketAddr::from_str("[fd12:3456::9]:48710").unwrap());
        assert_eq!(classify_transport_addr(&lan_v4, None), RouteKind::Lan);
        assert_eq!(classify_transport_addr(&lan_v6, None), RouteKind::Lan);
        assert_eq!(classify_transport_addr(&ula_v6, None), RouteKind::Lan);

        let pub_v4 = TransportAddr::Ip(SocketAddr::from_str("104.23.251.120:41234").unwrap());
        let pub_v6 = TransportAddr::Ip(SocketAddr::from_str("[240e:3b0::10]:41234").unwrap());
        assert_eq!(classify_transport_addr(&pub_v4, None), RouteKind::P2p);
        assert_eq!(classify_transport_addr(&pub_v6, None), RouteKind::P2p);

        let self_relay =
            TransportAddr::Relay(RelayUrl::from_str("http://107.172.127.175:8711").unwrap());
        assert_eq!(
            classify_transport_addr(&self_relay, Some("107.172.127.175")),
            RouteKind::SelfRelay
        );
        assert!(RouteKind::SelfRelay.is_relay());

        let n0_relay = TransportAddr::Relay(
            RelayUrl::from_str("https://aps1-1.relay.n0.iroh-canary.iroh.link").unwrap(),
        );
        assert_eq!(
            classify_transport_addr(&n0_relay, Some("desktop.homedns.net")),
            RouteKind::PublicRelay
        );
        assert!(RouteKind::PublicRelay.is_relay());
    }
}
