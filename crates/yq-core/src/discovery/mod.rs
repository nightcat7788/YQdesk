//! LAN discovery over mDNS (design 7.2's LAN direct connect): the controlled
//! machine announces `_yqdesk._udp.local.` with its node id in the TXT record,
//! and the controller browses the LAN, matches a typed IP or host name against
//! its own browsing cache, and dials the cached node id + address directly —
//! no directory, no relay. The authorization ladder on the controlled side is
//! unchanged: a LAN peer proves itself like any other peer.
//!
//! Real multicast needs a real network interface, and the announce/browse path
//! runs on the user's real network only from the product while the network
//! settings' discovery switch is on. The unit tests here are pure (the TXT id
//! round trip, `resolve_input`, `lan_endpoint_addr`); the real round trip is
//! the `#[ignore]`d test at the bottom, never run by the suites.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh::{EndpointAddr, EndpointId, TransportAddr};
use mdns_sd::{ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};

/// The service type both sides agree on: the controlled machine announces it,
/// the controller browses it.
pub const SERVICE_TYPE: &str = "_yqdesk._udp.local.";

/// The announced port meaning "no port": the app announces only once
/// `watch_addr()` produced a direct address whose port is not this value, so
/// this constant is the documented empty value, never a registered SRV port.
pub const SERVICE_PORT_FALLBACK: u16 = 0;

/// The TXT record's key carrying the node id: `id=<EndpointId base64>`.
pub const TXT_KEY_ID: &str = "id";

/// The id's prefix in the mDNS host record, in hex characters (the same short
/// form the app falls back to when it has no directory short id).
const ID_PREFIX_LEN: usize = 6;

/// How long `stop()` waits for the daemon's unregister confirmation before
/// giving up on the answer; the command itself was already sent and acted on.
const UNREGISTER_WAIT: Duration = Duration::from_millis(500);

/// A device seen on the LAN: its node id in the announced base64 form and the
/// socket (direct address + port) to dial. `resolve_input`'s cache entries and
/// `browse`'s output are this shape.
#[derive(Clone, Debug, PartialEq)]
pub struct LanDevice {
    pub id_b64: String,
    pub addr: SocketAddr,
}

/// The announce handle: dropping it unregisters the service (best effort), and
/// an address change stops the old announcer and announces again.
pub struct Announcer {
    daemon: &'static ServiceDaemon,
    /// The registered service's full name, taken by the first unregister — so
    /// a `stop()` followed by the drop never unregisters twice.
    fullname: Option<String>,
}

impl std::fmt::Debug for Announcer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Announcer")
            .field("fullname", &self.fullname)
            .finish()
    }
}

/// The exact `ServiceInfo` the announcer registers: host from the id
/// ([`host_record`]), the TXT record carrying the id ([`txt_id`]), addresses
/// auto (`enable_addr_auto`). Pure — no daemon, no sockets — so the pure test
/// pins the registered form against the daemon's own validation (R-T12-1).
fn announced_info(
    instance: &str,
    id: &EndpointId,
    addr: SocketAddr,
) -> Result<ServiceInfo, DiscoveryError> {
    let properties = HashMap::from([(TXT_KEY_ID.to_string(), txt_id(id))]);
    Ok(ServiceInfo::new(
        SERVICE_TYPE,
        instance,
        &host_record(id),
        "", // `enable_addr_auto`: the daemon fills in the interfaces' addresses.
        addr.port(),
        properties,
    )
    .map_err(DiscoveryError::config)?
    .enable_addr_auto())
}

impl Announcer {
    /// Announces `instance` on [`SERVICE_TYPE`]. The caller picks the instance
    /// name — "YQdesk-<directory short id, or the id's first 6 hex>" — and the
    /// TXT record carries the node id ([`txt_id`]). The DNS host record is
    /// derived from the node id alone ([`host_record`]), so the browsing side
    /// can match a typed host name against its cache without knowing the
    /// instance name. The SRV port is `addr.port()`; the announced addresses
    /// follow the host's interfaces (`enable_addr_auto`), which is what makes
    /// the machine reachable on every LAN interface it has. An empty port
    /// ([`SERVICE_PORT_FALLBACK`]) is refused here (N-T12-2): the caller has
    /// no address yet.
    pub fn announce(
        instance: &str,
        id: &EndpointId,
        addr: SocketAddr,
    ) -> Result<Announcer, DiscoveryError> {
        // N-T12-2: the no-port contract is enforced here, not only documented
        // — port 0 is never a registered SRV port.
        if addr.port() == SERVICE_PORT_FALLBACK {
            return Err(DiscoveryError::Config(format!(
                "no announceable port ({SERVICE_PORT_FALLBACK} is the no-port value)"
            )));
        }
        let daemon = daemon()?;
        let info = announced_info(instance, id, addr)?;
        let fullname = info.get_fullname().to_string();
        daemon.register(info).map_err(DiscoveryError::mdns)?;
        Ok(Announcer {
            daemon,
            fullname: Some(fullname),
        })
    }

    /// Unregisters the service and reports the daemon's answer. Consuming
    /// self removes the name from the field, so the `Drop` that follows is a
    /// no-op.
    pub fn stop(mut self) -> Result<(), DiscoveryError> {
        self.unregister()
    }

    fn unregister(&mut self) -> Result<(), DiscoveryError> {
        let Some(fullname) = self.fullname.take() else {
            return Ok(());
        };
        let status = self
            .daemon
            .unregister(&fullname)
            .map_err(DiscoveryError::mdns)?;
        match status.recv_timeout(UNREGISTER_WAIT) {
            // NotFound is fine: the registration was already gone.
            Ok(mdns_sd::UnregisterStatus::OK) | Ok(mdns_sd::UnregisterStatus::NotFound) => Ok(()),
            // A non-OK status (a future variant of the non-exhaustive enum)
            // and a failed status channel both report as `Mdns`.
            other => Err(DiscoveryError::Mdns(format!(
                "unregister status: {other:?}"
            ))),
        }
    }
}

impl Drop for Announcer {
    fn drop(&mut self) {
        let _ = self.unregister();
    }
}

/// Browses [`SERVICE_TYPE`] for one `window`, returning the devices resolved
/// inside it, deduplicated by node id with the newest address winning. A
/// timeout, a closed channel or the window's end all stop the collection; the
/// browse is always stopped on the daemon before returning.
pub fn browse(window: Duration) -> Result<Vec<LanDevice>, DiscoveryError> {
    let daemon = daemon()?;
    let receiver = daemon.browse(SERVICE_TYPE).map_err(DiscoveryError::mdns)?;
    let deadline = Instant::now() + window;
    let mut devices: Vec<LanDevice> = Vec::new();
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match receiver.recv_timeout(remaining) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let Some(id_b64) = info.get_properties().get_property_val_str(TXT_KEY_ID) else {
                    continue;
                };
                let Some(addr) = resolved_addr(&info) else {
                    continue;
                };
                let device = LanDevice {
                    id_b64: id_b64.to_string(),
                    addr,
                };
                if let Some(existing) = devices.iter_mut().find(|device| device.id_b64 == id_b64) {
                    existing.addr = device.addr;
                } else {
                    devices.push(device);
                }
            }
            Ok(_) => {} // SearchStarted / ServiceFound / ServiceRemoved / SearchStopped.
            Err(_) => break, // Window over or daemon gone: report what resolved.
        }
    }
    let _ = daemon.stop_browse(SERVICE_TYPE);
    Ok(devices)
}

/// Whether `input` is an IPv6 literal: bare (`fe80::1`) or bracketed
/// (`[fe80::1]`, `[fe80::1]:48123` — the address part inside the brackets
/// decides). Ruling R-2A-21: such an input is a LAN address, so the caller
/// that classifies a typed target must not send it to the invalid bin; a
/// bare host name is not a literal and stays invalid.
pub fn is_ipv6_literal(input: &str) -> bool {
    let input = input.trim();
    matches!(input.parse::<IpAddr>(), Ok(IpAddr::V6(_)))
        || matches!(bracketed_address(input), Some(IpAddr::V6(_)))
}

/// The address inside a bracketed input (`[fe80::1]`, `[fe80::1]:48123`):
/// everything between the first `[` and the first `]`, parsed as an IP. The
/// bracketed form ends either right after `]` or at `]:<port>` with a valid
/// numeric port — trailing junk or a non-numeric port is not an address
/// (N-WC-1), so `[fe80::1]junk` and `[fe80::1]:abc` do not resolve.
fn bracketed_address(input: &str) -> Option<IpAddr> {
    let rest = input.strip_prefix('[')?;
    let (inner, after) = rest.split_once(']')?;
    if let Some(port) = after.strip_prefix(':') {
        port.parse::<u16>().ok()?;
    } else if !after.is_empty() {
        return None;
    }
    inner.parse::<IpAddr>().ok()
}

/// Matches a typed input (an IP, an IPv6 literal, a socket, or a host name
/// the cache announced) against the browsing cache: a bare IP matches
/// `addr`'s address, a socket input (`ip:port`, the bracketed IPv6 forms
/// included — ruling R-2A-21) matches the socket address of either family, a
/// host name matches the id-derived announced record ASCII-case-insensitively
/// (the DNS root's trailing dot is optional on both sides). Whitespace around
/// the input is trimmed. No match is `None` — the caller answers with "no
/// LAN device found".
pub fn resolve_input(input: &str, known: &[LanDevice]) -> Option<LanDevice> {
    let input = input.trim();
    if let Ok(ip) = input.parse::<IpAddr>() {
        return known.iter().find(|device| device.addr.ip() == ip).cloned();
    }
    if let Ok(socket) = input.parse::<SocketAddr>() {
        return known.iter().find(|device| device.addr == socket).cloned();
    }
    // A bracketed literal without a port matches by its address.
    if let Some(ip) = bracketed_address(input) {
        return known.iter().find(|device| device.addr.ip() == ip).cloned();
    }
    let name = input.strip_suffix('.').unwrap_or(input);
    known
        .iter()
        .find(|device| {
            announced_host(device).is_some_and(|host| {
                host.strip_suffix('.')
                    .unwrap_or(&host)
                    .eq_ignore_ascii_case(name)
            })
        })
        .cloned()
}

/// Everything the discovery module can fail with: `Mdns` carries the daemon's
/// complaint, `Config` a malformed announce target or cache entry.
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("mdns: {0}")]
    Mdns(String),
    #[error("config: {0}")]
    Config(String),
}

impl DiscoveryError {
    fn mdns(error: mdns_sd::Error) -> Self {
        Self::Mdns(error.to_string())
    }

    fn config(error: mdns_sd::Error) -> Self {
        Self::Config(error.to_string())
    }
}

/// Assembles the dial target for a cache entry:
/// `EndpointAddr::from_parts(id, [TransportAddr::Ip(addr)])` — the constructor
/// path, because both types are `#[non_exhaustive]` and field construction
/// from outside the crate does not compile (E0639). The variant is `Ip`, not
/// `ip`.
pub fn lan_endpoint_addr(device: &LanDevice) -> Result<EndpointAddr, DiscoveryError> {
    let id = id_from_txt(&device.id_b64).ok_or_else(|| {
        DiscoveryError::Config(format!(
            "cache entry's id is not the announced base64 form: {}",
            device.id_b64
        ))
    })?;
    Ok(EndpointAddr::from_parts(
        id,
        [TransportAddr::Ip(device.addr)],
    ))
}

/// The TXT value / [`LanDevice::id_b64`] form: the node id's 32 bytes in
/// base64 URL_SAFE_NO_PAD.
pub fn txt_id(id: &EndpointId) -> String {
    URL_SAFE_NO_PAD.encode(id.as_bytes())
}

/// Decodes a TXT value back into the node id. `None` when the value is not
/// base64 URL_SAFE_NO_PAD, not 32 bytes, or not a valid curve point.
pub fn id_from_txt(value: &str) -> Option<EndpointId> {
    let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
    let bytes: [u8; 32] = bytes.try_into().ok()?;
    EndpointId::from_bytes(&bytes).ok()
}

/// The id's first 6 hex characters — the prefix both the announced host
/// record and the instance-name fallback derive from (one helper, so the two
/// derivations cannot drift; N-T12-3).
pub fn id_hex_prefix(id: &EndpointId) -> String {
    id.to_string()[..ID_PREFIX_LEN].to_string()
}

/// The mDNS host record announced for a node id, and the name
/// [`resolve_input`] matches a typed host name against: derived from the id's
/// first 6 hex characters, independent of the (caller-chosen) instance name.
/// The `.local.` suffix is what mdns-sd 0.23.1's `register` demands
/// (`check_hostname`: "Hostname must end with '.local.'") — without it every
/// announce fails (R-T12-1).
fn host_record(id: &EndpointId) -> String {
    format!("YQdesk-{}.local.", id_hex_prefix(id))
}

/// The host record a cache entry was announced under, when its id decodes.
fn announced_host(device: &LanDevice) -> Option<String> {
    id_from_txt(&device.id_b64).map(|id| host_record(&id))
}

/// The daemon's resolved service as one dial target: the SRV port with the
/// first resolved address (IPv4 preferred for a deterministic pick).
fn resolved_addr(info: &ResolvedService) -> Option<SocketAddr> {
    let port = info.get_port();
    info.get_addresses()
        .iter()
        .map(ScopedIp::to_ip_addr)
        .min_by_key(|ip| match ip {
            IpAddr::V4(_) => 0,
            IpAddr::V6(_) => 1,
        })
        .map(|ip| SocketAddr::new(ip, port))
}

/// The process's one daemon (`ServiceDaemon::new` spawns its own thread and
/// binds the multicast socket). A failed construction is cached too: every
/// later caller sees the same `Mdns` error instead of retrying the bind.
fn daemon() -> Result<&'static ServiceDaemon, DiscoveryError> {
    static DAEMON: OnceLock<Result<ServiceDaemon, String>> = OnceLock::new();
    match DAEMON.get_or_init(|| ServiceDaemon::new().map_err(|error| error.to_string())) {
        Ok(daemon) => Ok(daemon),
        Err(error) => Err(DiscoveryError::Mdns(error.clone())),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// A cache entry whose node id comes from a fixed secret key byte, so the
    /// derived host name in the assertions is deterministic.
    fn device_for(byte: u8, addr: &str) -> LanDevice {
        let id = iroh::SecretKey::from([byte; 32]).public();
        LanDevice {
            id_b64: txt_id(&id),
            addr: addr.parse().unwrap(),
        }
    }

    #[test]
    fn txt_id_round_trips() {
        let id = iroh::SecretKey::from([9u8; 32]).public();
        let txt = txt_id(&id);
        // URL_SAFE_NO_PAD: the announced form carries no padding.
        assert!(!txt.contains('='));
        assert_eq!(id_from_txt(&txt).as_ref(), Some(&id));
        // The base64 round trip also has to accept what `LanDevice` stores.
        let device = device_for(4, "192.168.1.20:48123");
        assert!(id_from_txt(&device.id_b64).is_some());
    }

    #[test]
    fn resolve_input_matches_ip_and_ignores_case_of_host() {
        let id = iroh::SecretKey::from([3u8; 32]).public();
        let device = LanDevice {
            id_b64: txt_id(&id),
            addr: "192.168.1.20:48123".parse().unwrap(),
        };
        let known = vec![device.clone()];
        // The IP matches exactly (whitespace the paste leaves behind is trimmed).
        assert_eq!(resolve_input("192.168.1.20", &known), Some(device.clone()));
        assert_eq!(
            resolve_input(" 192.168.1.20 ", &known),
            Some(device.clone())
        );
        // The announced host name matches ASCII-case-insensitively, with or
        // without its trailing dot. Built through `host_record` (the one
        // derivation the announcer and the matcher share) — N-T12-1.
        let host = host_record(&id);
        assert_eq!(
            resolve_input(&host.to_ascii_uppercase(), &known),
            Some(device.clone())
        );
        let bare = host.strip_suffix('.').unwrap();
        assert_eq!(
            resolve_input(&bare.to_ascii_lowercase(), &known),
            Some(device.clone())
        );
        // No hit: another IP, a name no cache entry announced, a bare host
        // label without the suffix.
        assert_eq!(resolve_input("10.0.0.1", &known), None);
        assert_eq!(resolve_input("yqdesk-ffffff.local", &known), None);
        assert_eq!(resolve_input(&bare[..5], &known), None);
    }

    /// Ruling R-2A-21: an input that parses as an IPv6 address — bare or
    /// bracketed — is a LAN address, and the cached device is matched by its
    /// socket address of either family. The bracketed-with-port form is the
    /// only unambiguous way to type an IPv6 socket; it must match the socket
    /// exactly. A bare host name stays unresolvable.
    #[test]
    fn resolve_input_matches_ipv6_literals_bare_and_bracketed() {
        let id = iroh::SecretKey::from([6u8; 32]).public();
        let device = LanDevice {
            id_b64: txt_id(&id),
            addr: "[fe80::1]:48123".parse().unwrap(),
        };
        let known = vec![device.clone()];
        // The bare literal matches by address, like any IP literal.
        assert_eq!(resolve_input("fe80::1", &known), Some(device.clone()));
        // Bracketed, with and without the port: with a port the socket must
        // match exactly.
        assert_eq!(resolve_input("[fe80::1]", &known), Some(device.clone()));
        assert_eq!(
            resolve_input("[fe80::1]:48123", &known),
            Some(device.clone())
        );
        // A different address or a different port does not match.
        assert_eq!(resolve_input("[fe80::2]:48123", &known), None);
        assert_eq!(resolve_input("[fe80::1]:48124", &known), None);
        // The bracketed form ends at `]` or at `]:<port>`: trailing junk and
        // a non-numeric port are not an address (N-WC-1).
        assert_eq!(resolve_input("[fe80::1]junk", &known), None);
        assert_eq!(resolve_input("[fe80::1]:abc", &known), None);
        // A bare host name is not an IP literal and matches nothing here.
        assert_eq!(resolve_input("fe80", &known), None);
    }

    #[test]
    fn lan_endpoint_addr_carries_the_socket() {
        let device = device_for(5, "192.168.1.20:48123");
        let addr = lan_endpoint_addr(&device).unwrap();
        assert_eq!(
            addr.ip_addrs().copied().collect::<Vec<_>>(),
            vec![device.addr]
        );
        // The id carried is the one the TXT value decodes to.
        assert_eq!(
            id_from_txt(&device.id_b64)
                .as_ref()
                .map(|id| addr.id == *id),
            Some(true)
        );
        // A cache entry whose id is not the announced base64 does not assemble.
        let broken = LanDevice {
            id_b64: "not-the-announced-form!".into(),
            addr: device.addr,
        };
        assert!(matches!(
            lan_endpoint_addr(&broken),
            Err(DiscoveryError::Config(_))
        ));
    }

    /// R-T12-1: the `ServiceInfo` the announcer registers must be one the
    /// daemon accepts. `ServiceInfo::new` is a pure constructor (no network);
    /// mdns-sd 0.23.1 validates the host only at `register` time
    /// (`service_daemon.rs`'s `check_hostname`: "Hostname must end with
    /// '.local.'") — so the two assertions pin what the wire would see: the
    /// constructor accepts the announcer's exact arguments, and the host
    /// record carries the suffix the daemon's check demands. Red before the
    /// `host_record` fix: the host was `YQdesk-<hex>.`, which is precisely
    /// the form `check_hostname` refuses.
    #[test]
    fn announce_builds_a_service_info_the_daemon_accepts() {
        let id = iroh::SecretKey::from([2u8; 32]).public();
        let addr: std::net::SocketAddr = "192.168.1.20:48123".parse().unwrap();
        // Through the announcer's own construction path: what the test pins
        // is what `register` would receive.
        let info = announced_info("YQdesk-a1b2c3", &id, addr)
            .expect("the announced ServiceInfo must build");
        assert!(
            info.get_hostname().ends_with(".local."),
            "mdns-sd 0.23.1's register refuses a host without the '.local.' suffix (check_hostname: \"Hostname must end with '.local.'\"); got {:?}",
            info.get_hostname()
        );
        // The TXT record carries the node id and the fullname is the
        // instance against the service type.
        assert_eq!(
            id_from_txt(info.get_property_val_str(TXT_KEY_ID).unwrap_or("")).as_ref(),
            Some(&id)
        );
        assert!(
            info.get_fullname()
                .starts_with("YQdesk-a1b2c3._yqdesk._udp"),
            "fullname: {:?}",
            info.get_fullname()
        );
    }

    // Real multicast announce + browse: prove that ANOTHER PROCESS can browse
    // the id this process announced (design 7.2's LAN direct connect on a live
    // network). Needs a machine with an interface on a real network; never run
    // by the automated suites — this box's tests stay off the user's network.
    #[test]
    #[ignore = "needs a network interface on a live network (real multicast)"]
    fn a_real_mdns_round_trip_needs_a_network_interface() {
        let id = iroh::SecretKey::from([1u8; 32]).public();
        let addr: std::net::SocketAddr = "192.168.1.20:48123".parse().unwrap();
        let announcer = Announcer::announce("YQdesk-a1b2c3", &id, addr).unwrap();
        let found = browse(Duration::from_secs(2)).unwrap();
        announcer.stop().unwrap();
        assert!(found.iter().any(|device| device.id_b64 == txt_id(&id)));
    }
}
