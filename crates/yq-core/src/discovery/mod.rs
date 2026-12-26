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

pub mod beacon;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh::{EndpointAddr, EndpointId, TransportAddr};
use mdns_sd::{ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};

pub use beacon::{
    BEACON_PORT, BeaconIdentity, bind_beacon_responder, build_probe_targets, probe_lan,
    probe_targets, probe_unicast_addrs, probe_unicast_addrs_filtered,
};

/// The service type both sides agree on: the controlled machine announces it,
/// the controller browses it.
pub const SERVICE_TYPE: &str = "_yqdesk._udp.local.";

/// The announced port meaning "no port": the app announces only once
/// `watch_addr()` produced a direct address whose port is not this value, so
/// this constant is the documented empty value, never a registered SRV port.
pub const SERVICE_PORT_FALLBACK: u16 = 0;

/// The TXT record's key carrying the node id: `id=<EndpointId base64>`.
pub const TXT_KEY_ID: &str = "id";
/// The TXT record's optional key carrying the advertised device display name.
pub const TXT_KEY_NAME: &str = "name";
/// The TXT record's optional key carrying the peer platform (`windows`, etc.).
pub const TXT_KEY_PLATFORM: &str = "plat";
/// The TXT record's optional key carrying the 9-digit directory short id.
pub const TXT_KEY_SHORT_ID: &str = "sid";

/// Maximum UTF-8 byte lengths stored in mDNS TXT metadata fields.
const TXT_MAX_NAME_BYTES: usize = 64;
const TXT_MAX_PLATFORM_BYTES: usize = 16;
const TXT_MAX_SHORT_ID_BYTES: usize = 16;

/// The id's prefix in the mDNS host record, in hex characters (the same short
/// form the app falls back to when it has no directory short id).
const ID_PREFIX_LEN: usize = 6;

/// How long `stop()` waits for the daemon's unregister confirmation before
/// giving up on the answer; the command itself was already sent and acted on.
const UNREGISTER_WAIT: Duration = Duration::from_millis(500);

/// Optional human-readable metadata advertised alongside the node id in mDNS
/// TXT records (`name`, `plat`, `sid`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanMetadata {
    pub name: String,
    pub platform: String,
    pub short_id: String,
}

/// A device seen on the LAN: its node id in the announced base64 form, the
/// preferred primary socket (`addr`) for UI display, all known reachable
/// sockets (`addrs`) for multi-NIC QUIC dialing, and optional metadata
/// (`name`, `platform`, `short_id`).
#[derive(Clone, Debug, PartialEq)]
pub struct LanDevice {
    pub id_b64: String,
    pub addr: SocketAddr,
    pub addrs: Vec<SocketAddr>,
    pub name: String,
    pub platform: String,
    pub short_id: String,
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
/// ([`host_record`]), the TXT record carrying the id ([`txt_id`]) and optional
/// metadata (`name`, `plat`, `sid`), addresses auto (`enable_addr_auto`). Pure
/// — no daemon, no sockets — so the pure test pins the registered form against
/// the daemon's own validation (R-T12-1).
fn announced_info_with_meta(
    instance: &str,
    id: &EndpointId,
    addr: SocketAddr,
    meta: &LanMetadata,
) -> Result<ServiceInfo, DiscoveryError> {
    let mut properties = HashMap::from([(TXT_KEY_ID.to_string(), txt_id(id))]);
    let name = sanitize_txt_value(&meta.name, TXT_MAX_NAME_BYTES);
    if !name.is_empty() {
        properties.insert(TXT_KEY_NAME.to_string(), name);
    }
    let platform = sanitize_txt_value(&meta.platform, TXT_MAX_PLATFORM_BYTES);
    if !platform.is_empty() {
        properties.insert(TXT_KEY_PLATFORM.to_string(), platform);
    }
    let short_id = sanitize_txt_value(&meta.short_id, TXT_MAX_SHORT_ID_BYTES);
    if !short_id.is_empty() {
        properties.insert(TXT_KEY_SHORT_ID.to_string(), short_id);
    }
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

#[cfg(test)]
fn announced_info(
    instance: &str,
    id: &EndpointId,
    addr: SocketAddr,
) -> Result<ServiceInfo, DiscoveryError> {
    announced_info_with_meta(instance, id, addr, &LanMetadata::default())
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
        Self::announce_meta(instance, id, addr, &LanMetadata::default())
    }

    /// Announces `instance` on [`SERVICE_TYPE`] with optional display metadata
    /// (`name`, `plat`, `sid`) attached to the TXT record.
    pub fn announce_meta(
        instance: &str,
        id: &EndpointId,
        addr: SocketAddr,
        meta: &LanMetadata,
    ) -> Result<Announcer, DiscoveryError> {
        // N-T12-2: the no-port contract is enforced here, not only documented
        // — port 0 is never a registered SRV port.
        if addr.port() == SERVICE_PORT_FALLBACK {
            return Err(DiscoveryError::Config(format!(
                "no announceable port ({SERVICE_PORT_FALLBACK} is the no-port value)"
            )));
        }
        let daemon = daemon()?;
        let info = announced_info_with_meta(instance, id, addr, meta)?;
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
                let Some(device) = device_from_resolved(&info) else {
                    continue;
                };
                if let Some(existing) = devices.iter_mut().find(|d| d.id_b64 == device.id_b64) {
                    merge_lan_device_in_place(existing, device);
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
        return known
            .iter()
            .find(|device| {
                device.addr.ip() == ip || device.addrs.iter().any(|addr| addr.ip() == ip)
            })
            .cloned();
    }
    if let Ok(socket) = input.parse::<SocketAddr>() {
        return known
            .iter()
            .find(|device| device.addr == socket || device.addrs.contains(&socket))
            .cloned();
    }
    // A bracketed literal without a port matches by its address.
    if let Some(ip) = bracketed_address(input) {
        return known
            .iter()
            .find(|device| {
                device.addr.ip() == ip || device.addrs.iter().any(|addr| addr.ip() == ip)
            })
            .cloned();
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
/// complaint, `Beacon` a UDP beacon socket/protocol failure, `Config` a
/// malformed announce target or cache entry.
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("mdns: {0}")]
    Mdns(String),
    #[error("beacon: {0}")]
    Beacon(String),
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

/// Assembles the dial target for a cache entry: injects all unique
/// non-loopback `SocketAddr`s from `device.addr` and `device.addrs` (falling
/// back to `[device.addr]` when only loopback sockets are present, such as in
/// local loopback unit tests).
pub fn lan_endpoint_addr(device: &LanDevice) -> Result<EndpointAddr, DiscoveryError> {
    let id = id_from_txt(&device.id_b64).ok_or_else(|| {
        DiscoveryError::Config(format!(
            "cache entry's id is not the announced base64 form: {}",
            device.id_b64
        ))
    })?;
    let mut non_loopback: Vec<SocketAddr> = Vec::new();
    for addr in std::iter::once(device.addr).chain(device.addrs.iter().copied()) {
        if addr.port() == SERVICE_PORT_FALLBACK
            || addr.ip().is_loopback()
            || addr.ip().is_unspecified()
        {
            continue;
        }
        if !non_loopback.contains(&addr) {
            non_loopback.push(addr);
        }
    }
    if non_loopback.is_empty() {
        non_loopback.push(device.addr);
    } else {
        non_loopback.sort_by_key(|a| addr_priority(a.ip()));
    }
    Ok(EndpointAddr::from_parts(
        id,
        non_loopback.into_iter().map(TransportAddr::Ip),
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

/// Whether `v4` falls in RFC 2544 `198.18.0.0/15`, commonly allocated by proxy
/// TUN virtual adapters (Clash/Sing-box) and not reachable across a physical LAN.
pub(crate) fn is_benchmark_v4(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    a == 198 && (b == 18 || b == 19)
}

fn is_ipv6_link_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

/// Deterministic priority key for picking a primary LAN address (smaller wins):
/// physical RFC 1918 LAN IPv4 (`192.168.x.x` > `10.x.x.x` > `172.16-31.x.x`)
/// ahead of other IPv4, IPv6, virtual TUN (`198.18.x.x`) / link-local
/// (`169.254.x.x`), and loopback/unspecified last.
pub fn addr_priority(ip: IpAddr) -> u8 {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() || v4.is_unspecified() {
                7
            } else if v4.is_link_local() || is_benchmark_v4(v4) {
                6
            } else {
                let [a, b, _, _] = v4.octets();
                if a == 192 && b == 168 {
                    0
                } else if a == 10 {
                    1
                } else if a == 172 && (16..=31).contains(&b) {
                    2
                } else {
                    3
                }
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() {
                7
            } else if is_ipv6_link_local(v6) {
                5
            } else {
                4
            }
        }
    }
}

/// Picks the best dialable socket address from an iterator of candidates,
/// ignoring port 0 (`SERVICE_PORT_FALLBACK`) and preferring physical LAN IPv4.
pub fn pick_preferred_addr(addrs: impl IntoIterator<Item = SocketAddr>) -> Option<SocketAddr> {
    addrs
        .into_iter()
        .filter(|a| a.port() != SERVICE_PORT_FALLBACK && !a.ip().is_unspecified())
        .min_by_key(|a| addr_priority(a.ip()))
}

/// Trims control characters and truncates `raw` on a UTF-8 char boundary to at
/// most `max_bytes` bytes.
pub(crate) fn sanitize_txt_value(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    if cleaned.len() <= max_bytes {
        return cleaned;
    }
    let mut end = max_bytes;
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].to_owned()
}

/// Merges `incoming` into `existing` (same `id_b64`): unions all non-zero
/// `SocketAddr`s, re-selects the preferred primary `addr`, and fills/updates
/// metadata whenever `incoming` provides non-empty values.
pub fn merge_lan_device_in_place(existing: &mut LanDevice, incoming: LanDevice) {
    let mut all: Vec<SocketAddr> = Vec::new();
    for addr in std::iter::once(existing.addr)
        .chain(existing.addrs.iter().copied())
        .chain(std::iter::once(incoming.addr))
        .chain(incoming.addrs.iter().copied())
    {
        if addr.port() == SERVICE_PORT_FALLBACK || addr.ip().is_unspecified() {
            continue;
        }
        if !all.contains(&addr) {
            all.push(addr);
        }
    }
    let has_non_loopback = all.iter().any(|a| !a.ip().is_loopback());
    if has_non_loopback {
        all.retain(|a| !a.ip().is_loopback());
    }
    all.sort_by_key(|a| addr_priority(a.ip()));
    if let Some(&best) = all.first() {
        existing.addr = best;
    }
    existing.addrs = all;
    if !incoming.name.trim().is_empty() {
        existing.name = incoming.name;
    }
    if !incoming.platform.trim().is_empty() {
        existing.platform = incoming.platform;
    }
    if !incoming.short_id.trim().is_empty() {
        existing.short_id = incoming.short_id;
    }
}

/// Converts a resolved mDNS service into a [`LanDevice`], collecting all
/// non-loopback interface addresses and gracefully parsing optional TXT
/// metadata (`name`, `plat`, `sid`) while staying compatible with legacy
/// `id`-only records.
fn device_from_resolved(info: &ResolvedService) -> Option<LanDevice> {
    let id_b64 = info.get_properties().get_property_val_str(TXT_KEY_ID)?;
    id_from_txt(id_b64)?;
    let port = info.get_port();
    if port == SERVICE_PORT_FALLBACK {
        return None;
    }
    let mut addrs: Vec<SocketAddr> = Vec::new();
    for ip in info.get_addresses().iter().map(ScopedIp::to_ip_addr) {
        if ip.is_unspecified() {
            continue;
        }
        let sock = SocketAddr::new(ip, port);
        if !addrs.contains(&sock) {
            addrs.push(sock);
        }
    }
    if addrs.is_empty() {
        return None;
    }
    if addrs.iter().any(|a| !a.ip().is_loopback()) {
        addrs.retain(|a| !a.ip().is_loopback());
    }
    addrs.sort_by_key(|a| addr_priority(a.ip()));
    let primary = addrs[0];
    let props = info.get_properties();
    let name = props
        .get_property_val_str(TXT_KEY_NAME)
        .map(|v| sanitize_txt_value(v, TXT_MAX_NAME_BYTES))
        .unwrap_or_default();
    let platform = props
        .get_property_val_str(TXT_KEY_PLATFORM)
        .map(|v| sanitize_txt_value(v, TXT_MAX_PLATFORM_BYTES))
        .unwrap_or_default();
    let short_id = props
        .get_property_val_str(TXT_KEY_SHORT_ID)
        .map(|v| sanitize_txt_value(v, TXT_MAX_SHORT_ID_BYTES))
        .unwrap_or_default();
    Some(LanDevice {
        id_b64: id_b64.to_string(),
        addr: primary,
        addrs,
        name,
        platform,
        short_id,
    })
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
        let sock: SocketAddr = addr.parse().unwrap();
        LanDevice {
            id_b64: txt_id(&id),
            addr: sock,
            addrs: vec![sock],
            name: String::new(),
            platform: String::new(),
            short_id: String::new(),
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
        let sock: SocketAddr = "192.168.1.20:48123".parse().unwrap();
        let device = LanDevice {
            id_b64: txt_id(&id),
            addr: sock,
            addrs: vec![sock, "10.0.0.20:48123".parse().unwrap()],
            name: "DevBox".into(),
            platform: "windows".into(),
            short_id: "123456789".into(),
        };
        let known = vec![device.clone()];
        // The IP matches exactly (whitespace the paste leaves behind is trimmed).
        assert_eq!(resolve_input("192.168.1.20", &known), Some(device.clone()));
        assert_eq!(
            resolve_input(" 192.168.1.20 ", &known),
            Some(device.clone())
        );
        // Secondary NIC IP in `addrs` also matches.
        assert_eq!(resolve_input("10.0.0.20", &known), Some(device.clone()));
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
        let sock: SocketAddr = "[fe80::1]:48123".parse().unwrap();
        let device = LanDevice {
            id_b64: txt_id(&id),
            addr: sock,
            addrs: vec![sock],
            name: String::new(),
            platform: String::new(),
            short_id: String::new(),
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
            addrs: vec![device.addr],
            name: String::new(),
            platform: String::new(),
            short_id: String::new(),
        };
        assert!(matches!(
            lan_endpoint_addr(&broken),
            Err(DiscoveryError::Config(_))
        ));
    }

    #[test]
    fn lan_endpoint_addr_injects_all_non_loopback_and_prefers_physical_private_ipv4() {
        let id = iroh::SecretKey::from([8u8; 32]).public();
        let lan_192: SocketAddr = "192.168.31.93:65057".parse().unwrap();
        let lan_10: SocketAddr = "10.0.5.12:65057".parse().unwrap();
        let tun_198: SocketAddr = "198.18.0.1:65057".parse().unwrap();
        let apipa: SocketAddr = "169.254.1.2:65057".parse().unwrap();
        let loopback: SocketAddr = "127.0.0.1:65057".parse().unwrap();

        assert_eq!(
            pick_preferred_addr([loopback, apipa, tun_198, lan_10, lan_192]),
            Some(lan_192)
        );
        assert_eq!(
            pick_preferred_addr([loopback, apipa, tun_198, lan_10]),
            Some(lan_10)
        );

        let device = LanDevice {
            id_b64: txt_id(&id),
            addr: tun_198,
            addrs: vec![loopback, tun_198, lan_10, lan_192],
            name: "MultiNic".into(),
            platform: "windows".into(),
            short_id: String::new(),
        };
        let ep = lan_endpoint_addr(&device).unwrap();
        let ips: Vec<SocketAddr> = ep.ip_addrs().copied().collect();
        assert!(!ips.contains(&loopback), "loopback must be excluded");
        assert!(ips.contains(&lan_192));
        assert!(ips.contains(&lan_10));
        assert!(ips.contains(&tun_198));
        assert_eq!(ips.len(), 3);
    }

    #[test]
    fn announce_meta_populates_txt_and_tolerates_legacy_id_only() {
        let id = iroh::SecretKey::from([10u8; 32]).public();
        let addr: SocketAddr = "192.168.1.20:48123".parse().unwrap();
        let meta = LanMetadata {
            name: "办公电脑".into(),
            platform: "windows".into(),
            short_id: "123456789".into(),
        };
        let info = announced_info_with_meta("YQdesk-123456789", &id, addr, &meta)
            .expect("ServiceInfo with metadata must build");
        assert_eq!(info.get_property_val_str(TXT_KEY_NAME), Some("办公电脑"));
        assert_eq!(info.get_property_val_str(TXT_KEY_PLATFORM), Some("windows"));
        assert_eq!(
            info.get_property_val_str(TXT_KEY_SHORT_ID),
            Some("123456789")
        );

        // Legacy id-only ServiceInfo has no name/plat/sid properties.
        let legacy = announced_info("YQdesk-a1b2c3", &id, addr).unwrap();
        assert!(legacy.get_property_val_str(TXT_KEY_ID).is_some());
        assert_eq!(legacy.get_property_val_str(TXT_KEY_NAME), None);
        assert_eq!(legacy.get_property_val_str(TXT_KEY_PLATFORM), None);
        assert_eq!(legacy.get_property_val_str(TXT_KEY_SHORT_ID), None);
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
