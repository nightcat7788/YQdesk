//! Physical network adapter discovery, TUN/VPN/Fake-IP detection, direct-bind
//! IPv4 selection, and plain-language proxy/router troubleshooting helpers.
//!
//! Used by:
//! - `yq-ffi` (`relay_resolver`) when the user opts into binding QUIC sockets
//!   directly to a hardware-backed physical IPv4 interface so local proxy TUN
//!   default routes (Clash / Mihomo / Surge / Sing-box / v2rayN) do not force
//!   LAN or P2P sessions onto a relay.
//! - `yq_core::doctor` to surface active TUN interfaces, Fake-IP interception,
//!   one-click proxy `DIRECT` rules, and a copyable router/proxy AI prompt.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::doctor::{DoctorItem, is_global_unicast_ipv6, parse_http_url_host_port};

/// Snapshot of local physical vs virtual/TUN network interfaces and proxy hints.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalNetworkInventory {
    /// Hardware-backed non-virtual IPv4 addresses suitable for direct P2P bind.
    pub physical_ipv4: Vec<Ipv4Addr>,
    /// Globally routable IPv6 unicast addresses on local interfaces.
    pub global_ipv6: Vec<Ipv6Addr>,
    /// Detected active virtual/TUN/VPN interface names (deduplicated).
    pub tun_interfaces: Vec<String>,
    /// Detected proxy environment variable (`HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY`).
    pub proxy_env: Option<String>,
    /// Whether any local route or interface uses RFC 2544 Fake-IP (`198.18.0.0/15`).
    pub fake_ip_detected: bool,
}

impl LocalNetworkInventory {
    pub fn tun_detected(&self) -> bool {
        !self.tun_interfaces.is_empty() || self.fake_ip_detected
    }

    pub fn tun_summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.tun_interfaces.is_empty() {
            parts.push(format!("TUN/虚拟网卡：{}", self.tun_interfaces.join(", ")));
        }
        if self.fake_ip_detected {
            parts.push("检测到 Fake-IP (198.18.0.0/15)".to_owned());
        }
        if let Some(proxy) = &self.proxy_env {
            parts.push(format!("环境变量代理：{proxy}"));
        }
        parts.join("；")
    }
}

/// Returns `true` for RFC 2544 benchmark range `198.18.0.0/15`, widely used by
/// Clash / Mihomo / Surge / Sing-box Fake-IP DNS engines.
pub fn is_fake_ip_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 198 && (b == 18 || b == 19)
}

/// Returns `true` if `ip` cannot be used as a physical direct-bind IPv4 address.
pub fn is_unusable_direct_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || is_fake_ip_v4(ip)
}

/// Returns `true` if an adapter name clearly identifies a virtual, TUN, VPN,
/// container, or hypervisor overlay interface rather than a physical NIC.
pub fn is_virtual_or_tun_interface_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "utun",
        "tun",
        "tap",
        "wg",
        "tailscale",
        "zt",
        "awdl",
        "llw",
        "anpi",
        "bridge",
        "vethernet",
        "docker",
        "br-",
        "veth",
        "virbr",
        "vmnet",
        "vmware",
        "virtualbox",
        "vbox",
        "vpn",
        "loopback",
        "lo",
    ];
    if PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    const SUBSTRINGS: &[&str] = &[
        "wintun",
        "tap-windows",
        "mihomo",
        "clash",
        "sing-box",
        "singbox",
        "surge",
        "v2ray",
        "nekoray",
        "flclash",
        "atrust",
        "wireguard",
        "tailscale",
        "zerotier",
        "hyper-v",
        "wsl",
        "virtual",
        "loopback",
        "bluetooth",
        "teredo",
        "isatap",
        "npcap",
        "gnb",
        "p2pnet",
        "vpn",
    ];
    SUBSTRINGS.iter().any(|s| lower.contains(s))
}

/// Returns `true` if an adapter name specifically looks like a proxy/VPN TUN
/// tunnel (as opposed to benign hypervisor/WSL/Bluetooth virtual adapters) that
/// commonly hijacks default routing and breaks P2P direct connections.
pub fn is_proxy_tun_interface_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    const TUN_PREFIXES: &[&str] = &["utun", "tun", "tap", "wg", "tailscale", "vpn"];
    const TUN_SUBSTRINGS: &[&str] = &[
        "wintun",
        "tap-windows",
        "mihomo",
        "clash",
        "sing-box",
        "singbox",
        "surge",
        "v2ray",
        "nekoray",
        "flclash",
        "atrust",
        "wireguard",
        "tailscale",
        "meta",
    ];
    TUN_PREFIXES.iter().any(|p| lower.starts_with(p))
        || TUN_SUBSTRINGS.iter().any(|s| lower.contains(s))
}

/// Pure inventory classifier accepting `(name, ip, is_hardware_up)` tuples so
/// unit tests can deterministically exercise Windows/macOS/Linux edge cases.
pub fn classify_interfaces<I>(
    entries: I,
    default_route_v4: Option<Ipv4Addr>,
    proxy_env: Option<String>,
) -> LocalNetworkInventory
where
    I: IntoIterator<Item = (String, IpAddr, bool)>,
{
    let mut inv = LocalNetworkInventory {
        proxy_env,
        ..Default::default()
    };
    if default_route_v4.is_some_and(is_fake_ip_v4) {
        inv.fake_ip_detected = true;
    }

    for (name, ip, is_hardware_up) in entries {
        let canonical = ip.to_canonical();
        if let IpAddr::V4(v4) = canonical
            && is_fake_ip_v4(v4)
        {
            inv.fake_ip_detected = true;
        }
        if is_proxy_tun_interface_name(&name)
            && !canonical.is_loopback()
            && !canonical.is_unspecified()
            && !inv.tun_interfaces.iter().any(|existing| existing == &name)
        {
            inv.tun_interfaces.push(name.clone());
        }
        match canonical {
            IpAddr::V4(v4) => {
                if is_hardware_up
                    && !is_unusable_direct_ipv4(v4)
                    && !is_virtual_or_tun_interface_name(&name)
                    && !inv.physical_ipv4.contains(&v4)
                {
                    inv.physical_ipv4.push(v4);
                }
            }
            IpAddr::V6(v6) => {
                if is_global_unicast_ipv6(v6)
                    && !is_virtual_or_tun_interface_name(&name)
                    && !inv.global_ipv6.contains(&v6)
                {
                    inv.global_ipv6.push(v6);
                }
            }
        }
    }

    if let Some(preferred) = default_route_v4 {
        inv.physical_ipv4.sort_by_key(|ip| *ip != preferred);
    }
    inv.physical_ipv4.truncate(3);
    inv
}

/// Chooses the best hardware-backed physical IPv4 bind address when the user
/// enabled direct physical NIC bypass (`direct_physical_nic = true`).
pub fn pick_physical_bind_ipv4(
    inv: &LocalNetworkInventory,
    default_route_v4: Option<Ipv4Addr>,
) -> Option<Ipv4Addr> {
    if let Some(def) = default_route_v4
        && inv.physical_ipv4.contains(&def)
    {
        return Some(def);
    }
    inv.physical_ipv4.first().copied()
}

/// Resolves a direct-bind `SocketAddr` (`<physical_ipv4>:0`) on the current
/// host when `enabled` is `true`, or `None` when disabled / no physical IPv4 is
/// available.
pub fn resolve_physical_bind_addr(enabled: bool) -> Option<SocketAddr> {
    if !enabled {
        return None;
    }
    let inv = probe_local_network_inventory();
    let default_v4 = probe_default_route_ipv4();
    pick_physical_bind_ipv4(&inv, default_v4).map(|ip| SocketAddr::V4(SocketAddrV4::new(ip, 0)))
}

#[cfg(windows)]
fn is_hardware_interface_up(iface: &if_addrs::Interface) -> bool {
    use windows_sys::Win32::NetworkManagement::{
        IpHelper::{GetIfEntry2, MIB_IF_ROW2},
        Ndis::IfOperStatusUp,
    };

    let Some(index) = iface.index.filter(|&n| n != 0) else {
        return false;
    };
    // SAFETY: zero-initialized `MIB_IF_ROW2` with `InterfaceIndex` set is the
    // documented input contract for `GetIfEntry2`.
    let mut row: MIB_IF_ROW2 = unsafe { std::mem::zeroed() };
    row.InterfaceIndex = index;
    // SAFETY: `row` is valid caller-owned writable memory for the duration of
    // the synchronous Win32 call.
    let status = unsafe { GetIfEntry2(&mut row) };
    const HARDWARE_INTERFACE_BIT: u8 = 1;
    status == 0
        && row.OperStatus == IfOperStatusUp
        && (row.InterfaceAndOperStatusFlags._bitfield & HARDWARE_INTERFACE_BIT) != 0
}

#[cfg(target_os = "macos")]
fn is_hardware_interface_up(iface: &if_addrs::Interface) -> bool {
    iface
        .name
        .strip_prefix("en")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn is_hardware_interface_up(iface: &if_addrs::Interface) -> bool {
    !is_virtual_or_tun_interface_name(&iface.name)
}

fn probe_default_route_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect(SocketAddrV4::new(Ipv4Addr::new(223, 5, 5, 5), 53))
        .ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4),
        _ => None,
    }
}

/// The prefix length reported by the adapter is authoritative. On Windows
/// the first entry in the separate prefix list can be a /32 host route.
#[derive(Clone, Copy, Debug)]
struct LanAddress {
    ip: IpAddr,
    prefix: u8,
    physical: bool,
}

impl LanAddress {
    fn from_interface(iface: &if_addrs::Interface) -> Self {
        let ip = iface.ip().to_canonical();
        let prefix = match &iface.addr {
            if_addrs::IfAddr::V4(addr) => addr.prefixlen,
            if_addrs::IfAddr::V6(addr) if ip.is_ipv4() => addr.prefixlen.saturating_sub(96),
            if_addrs::IfAddr::V6(addr) => addr.prefixlen,
        };
        let physical = iface.is_oper_up()
            && !iface.is_p2p()
            && !is_virtual_or_tun_interface_name(&iface.name)
            && is_hardware_interface_up(iface);
        #[cfg(target_os = "linux")]
        let physical = physical
            && std::path::Path::new("/sys/class/net")
                .join(&iface.name)
                .join("device")
                .exists();
        Self {
            ip,
            prefix,
            physical,
        }
    }

    fn contains_host(&self, peer: IpAddr) -> bool {
        match (self.ip, peer) {
            (IpAddr::V4(local), IpAddr::V4(peer)) if (1..=30).contains(&self.prefix) => {
                let mask = u32::MAX << (32 - self.prefix);
                let host = peer.to_bits() & !mask;
                local.to_bits() & mask == peer.to_bits() & mask && host != 0 && host != !mask
            }
            (IpAddr::V6(local), IpAddr::V6(peer)) if (1..=127).contains(&self.prefix) => {
                let mask = u128::MAX << (128 - self.prefix);
                local.to_bits() & mask == peer.to_bits() & mask && peer.to_bits() & !mask != 0
            }
            _ => false,
        }
    }
}

#[derive(Default)]
struct LanInventory {
    // Keep virtual addresses too. None of our own addresses is a peer.
    addresses: Vec<LanAddress>,
    default_v4: Option<Ipv4Addr>,
}

fn is_private_unicast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

impl LanInventory {
    fn contains_peer(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        if !is_private_unicast(ip) || self.addresses.iter().any(|a| a.ip == ip) {
            return false;
        }
        // An overlapping tunnel (e.g. GNB /16 on a physical 10/8) must not
        // inherit LAN privileges from the less specific physical prefix.
        let mut longest_physical = 0;
        let mut longest_virtual = 0;
        for addr in &self.addresses {
            if addr.contains_host(ip) {
                if addr.physical && is_private_unicast(addr.ip) {
                    longest_physical = longest_physical.max(addr.prefix);
                } else {
                    longest_virtual = longest_virtual.max(addr.prefix);
                }
            }
        }
        longest_physical > longest_virtual
    }

    fn display_ipv4(&self) -> Option<Ipv4Addr> {
        self.addresses
            .iter()
            .filter_map(|addr| match addr.ip {
                IpAddr::V4(v4)
                    if addr.physical
                        && is_private_unicast(addr.ip)
                        && addr.contains_host(addr.ip) =>
                {
                    Some(v4)
                }
                _ => None,
            })
            .min_by_key(|v4| (v4.is_link_local(), Some(*v4) != self.default_v4, *v4))
    }
}

fn with_lan_inventory<T>(read: impl FnOnce(&LanInventory) -> T) -> T {
    static CACHE: Mutex<Option<(Instant, LanInventory)>> = Mutex::new(None);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, inv)) = cache.as_ref()
        && at.elapsed() < Duration::from_secs(1)
    {
        return read(inv);
    }
    let inventory = LanInventory {
        addresses: if_addrs::get_if_addrs()
            .unwrap_or_default()
            .iter()
            .map(LanAddress::from_interface)
            .collect(),
        default_v4: probe_default_route_ipv4(),
    };
    let result = read(&inventory);
    *cache = Some((Instant::now(), inventory));
    result
}

/// A private unicast peer on a currently active physical LAN prefix.
/// This does not authenticate a peer or grant access to a virtual network.
pub fn is_on_link_lan(ip: IpAddr) -> bool {
    is_private_unicast(ip.to_canonical()) && with_lan_inventory(|inv| inv.contains_peer(ip))
}

/// Physical LAN address for the local device card, independent of discovery.
pub fn local_lan_ipv4() -> Option<Ipv4Addr> {
    with_lan_inventory(LanInventory::display_ipv4)
}

fn read_proxy_env_hint() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                // Redact any embedded userinfo credentials before surfacing in UI.
                let clean = match trimmed.split_once("://") {
                    Some((scheme, rest)) => match rest.rsplit_once('@') {
                        Some((_, host)) => format!("{scheme}://{host}"),
                        None => trimmed.to_owned(),
                    },
                    None => trimmed.to_owned(),
                };
                return Some(format!("{key}={clean}"));
            }
        }
    }
    None
}

/// Enumerates local interfaces, hardware physical IPv4 candidates, global IPv6,
/// active proxy TUN interfaces, and Fake-IP hints.
pub fn probe_local_network_inventory() -> LocalNetworkInventory {
    let default_v4 = probe_default_route_ipv4();
    let proxy_env = read_proxy_env_hint();
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return classify_interfaces(std::iter::empty(), default_v4, proxy_env);
    };
    let mapped = ifaces
        .into_iter()
        .map(|i| {
            let hw = is_hardware_interface_up(&i);
            let ip = i.ip();
            (i.name, ip, hw)
        })
        .collect::<Vec<_>>();
    classify_interfaces(mapped, default_v4, proxy_env)
}

/// Classifies local TUN/proxy status into a [`DoctorItem`] (`id = "proxy_tun"`).
pub fn classify_proxy_tun(inv: &LocalNetworkInventory, direct_physical_nic: bool) -> DoctorItem {
    let label = "代理 / TUN 与直连穿透".to_owned();
    let phys_hint = if inv.physical_ipv4.is_empty() {
        "未识别到硬件物理 IPv4 网卡".to_owned()
    } else {
        let joined = inv
            .physical_ipv4
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!("物理网卡 IPv4: {joined}")
    };

    if inv.tun_detected() {
        let tun_desc = inv.tun_summary();
        let (status, detail) = if direct_physical_nic && !inv.physical_ipv4.is_empty() {
            (
                "ok",
                format!(
                    "检测到 {tun_desc}；已开启「物理网卡穿透直连」（{phys_hint}），P2P/局域网优先绕过虚拟隧道"
                ),
            )
        } else {
            (
                "warn",
                format!(
                    "检测到 {tun_desc}（{phys_hint}）；代理 TUN 可能劫持 UDP 打洞导致被迫走中继，建议开启「物理网卡穿透直连」或添加 DIRECT 规则"
                ),
            )
        };
        return DoctorItem {
            id: "proxy_tun".to_owned(),
            label,
            status: status.to_owned(),
            latency_ms: 0,
            detail,
        };
    }

    if let Some(proxy) = &inv.proxy_env {
        return DoctorItem {
            id: "proxy_tun".to_owned(),
            label,
            status: "ok".to_owned(),
            latency_ms: 0,
            detail: format!("未发现接管默认路由的 TUN 虚拟网卡（存在 {proxy}）；{phys_hint}"),
        };
    }

    DoctorItem {
        id: "proxy_tun".to_owned(),
        label,
        status: "ok".to_owned(),
        latency_ms: 0,
        detail: format!("未检测到代理 TUN/Fake-IP 劫持，直连通道干净（{phys_hint}）"),
    }
}

/// Builds a copy-ready Clash / Mihomo / Surge / Sing-box `DIRECT` bypass rules
/// snippet covering YQdesk + OpenGNB processes, configured directory/relay
/// host, OpenGNB virtual subnet (`10.199.0.0/16`), default Index host, and N0
/// fallback endpoints.
pub fn build_proxy_direct_rules(server_url: &str, relay_url: Option<&str>) -> String {
    build_proxy_direct_rules_with_gnb(
        server_url,
        relay_url,
        Some(crate::gnb::DEFAULT_GNB_INDEX_ADDR),
    )
}

/// Like [`build_proxy_direct_rules`], accepting an explicit OpenGNB Index
/// address (`host/port`, e.g. `107.172.127.175/9001`).
pub fn build_proxy_direct_rules_with_gnb(
    server_url: &str,
    relay_url: Option<&str>,
    gnb_index_addr: Option<&str>,
) -> String {
    let mut hosts: Vec<String> = Vec::new();
    let mut ips: Vec<String> = Vec::new();
    let mut push_raw_host = |raw_host: &str| {
        let host = raw_host.trim().trim_matches(|c| c == '[' || c == ']');
        if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
            return;
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            let cidr = match ip {
                IpAddr::V4(v4) => format!("{v4}/32"),
                IpAddr::V6(v6) => format!("{v6}/128"),
            };
            if !ips.contains(&cidr) {
                ips.push(cidr);
            }
        } else if !hosts.iter().any(|h| h.eq_ignore_ascii_case(host)) {
            hosts.push(host.to_owned());
        }
    };
    let mut push_url = |raw: &str| {
        if let Ok((_, host, _)) = parse_http_url_host_port(raw) {
            push_raw_host(&host);
        }
    };
    push_url(server_url);
    if let Some(relay) = relay_url {
        push_url(relay);
    }
    let gnb_index_port = gnb_index_addr
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|addr| {
            let (host, port) = addr.split_once('/')?;
            push_raw_host(host);
            port.trim().parse::<u16>().ok()
        })
        .unwrap_or(9001);

    let mut lines = vec![
        "# YQdesk + OpenGNB 直连分流规则 (Clash / Mihomo / Surge)".to_owned(),
        format!(
            "# 放行本地进程、OpenGNB 虚拟网段 (10.199.0.0/16)、Index 寻址 (UDP {gnb_index_port}) 与局域网信标 (UDP 48710)"
        ),
        "rules:".to_owned(),
        "  - PROCESS-NAME,yqdesk_flutter.exe,DIRECT".to_owned(),
        "  - PROCESS-NAME,yq-service.exe,DIRECT".to_owned(),
        "  - PROCESS-NAME,yq-cli.exe,DIRECT".to_owned(),
        "  - PROCESS-NAME,yqdesk_flutter,DIRECT".to_owned(),
        "  - PROCESS-NAME,gnb.exe,DIRECT".to_owned(),
        "  - PROCESS-NAME,gnb,DIRECT".to_owned(),
        "  - IP-CIDR,10.199.0.0/16,DIRECT,no-resolve".to_owned(),
    ];
    for host in &hosts {
        lines.push(format!("  - DOMAIN,{host},DIRECT"));
    }
    for ip in &ips {
        lines.push(format!("  - IP-CIDR,{ip},DIRECT,no-resolve"));
    }
    lines.push("  - DOMAIN-SUFFIX,iroh.link,DIRECT".to_owned());
    lines.push("  - DOMAIN-SUFFIX,n0.computer,DIRECT".to_owned());

    lines.push(String::new());
    lines.push("# Fake-IP 跳过列表 (dns.fake-ip-filter)".to_owned());
    for host in &hosts {
        lines.push(format!("  - '{host}'"));
    }
    lines.push("  - '+.199.10.in-addr.arpa'".to_owned());
    lines.join("\n")
}

/// Builds a concise, ready-to-paste AI troubleshooting prompt tailored to the
/// current network doctor findings (IPv6 / UPnP router setup or Clash TUN bypass).
pub fn build_router_ai_prompt(
    server_url: &str,
    inv: &LocalNetworkInventory,
    udp_ok: bool,
    grade: &str,
) -> String {
    let v6_state = if inv.global_ipv6.is_empty() {
        "无公网 IPv6"
    } else {
        "已有全局单播 IPv6"
    };
    let tun_state = if inv.tun_detected() {
        inv.tun_summary()
    } else {
        "未检测到代理 TUN".to_owned()
    };
    let udp_state = if udp_ok {
        "自建中继 UDP 1380B 探针畅通"
    } else {
        "UDP 1380B 快速通道受限或超时"
    };
    let srv = if server_url.trim().is_empty() {
        "未配置自建目录服（纯局域网/票据）"
    } else {
        server_url.trim()
    };

    format!(
        "我正在使用基于 QUIC/iroh 的 YQdesk 远程桌面，当前链路体检评级为 [{grade}]：\n\
         - 服务器：{srv}\n\
         - 本机网络：{v6_state}，物理 IPv4 数量 {}，{tun_state}\n\
         - UDP 探测：{udp_state}\n\
         请按步骤帮我排查并给出可执行配置：\n\
         1. 如果本机开启了 Clash / Mihomo / Surge / Sing-box TUN 模式，如何为 YQdesk / OpenGNB 进程、虚拟网段 10.199.0.0/16、Index UDP 9001 与域名添加 DIRECT 与 fake-ip-filter 跳过规则？\n\
         2. 如何在家用光猫/路由器开启公网 IPv6（或关闭 IPv6 防火墙拦截 UDP）以及开启 UPnP / Full-Cone NAT，提高 P2P 直连率？",
        inv.physical_ipv4.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lan_addr(ip: &str, prefix: u8, physical: bool) -> LanAddress {
        LanAddress {
            ip: ip.parse().unwrap(),
            prefix,
            physical,
        }
    }

    #[test]
    fn lan_peer_requires_an_active_physical_prefix_and_a_distinct_host() {
        let inv = LanInventory {
            addresses: vec![
                lan_addr("192.168.31.63", 25, true),
                lan_addr("192.168.31.64", 32, false),
                lan_addr("10.199.0.1", 16, false),
                lan_addr("172.16.1.1", 0, true),
                lan_addr("fd42:31::1", 64, true),
                lan_addr("fe80::1", 64, true),
            ],
            default_v4: None,
        };
        for peer in [
            "192.168.31.92",
            "::ffff:192.168.31.92",
            "fd42:31::2",
            "fe80::2",
        ] {
            assert!(inv.contains_peer(peer.parse().unwrap()), "{peer}");
        }
        for peer in [
            "192.168.31.63",
            "::ffff:192.168.31.63",
            "192.168.31.64",
            "192.168.31.0",
            "192.168.31.127",
            "192.168.31.128",
            "10.199.0.2",
            "172.16.1.2",
            "127.0.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "1.1.1.1",
            "::",
            "::1",
            "ff02::1",
            "fd42:31::",
            "fd42:31::1",
            "fd42:32::1",
            "2001:db8::1",
        ] {
            assert!(!inv.contains_peer(peer.parse().unwrap()), "{peer}");
        }
    }

    #[test]
    fn physical_card_address_prefers_default_without_counting_overlapping_tunnels() {
        let mut inv = LanInventory {
            addresses: vec![
                lan_addr("169.254.1.2", 16, true),
                lan_addr("10.1.2.3", 8, true),
                lan_addr("192.168.31.63", 24, true),
                lan_addr("10.199.0.1", 16, false),
            ],
            default_v4: Some(Ipv4Addr::new(192, 168, 31, 63)),
        };
        assert_eq!(inv.display_ipv4(), inv.default_v4);
        assert!(inv.contains_peer("10.3.2.1".parse().unwrap()));
        assert!(!inv.contains_peer("10.199.0.2".parse().unwrap()));
        inv.default_v4 = Some(Ipv4Addr::new(10, 199, 0, 1));
        assert_eq!(inv.display_ipv4(), Some(Ipv4Addr::new(10, 1, 2, 3)));
        assert_eq!(LanInventory::default().display_ipv4(), None);
        for name in ["P2PNet", "utun5", "Work VPN", "vEthernet", "WireGuard"] {
            assert!(is_virtual_or_tun_interface_name(name));
        }
    }

    #[test]
    fn classifies_physical_vs_tun_and_detects_fake_ip() {
        let entries = vec![
            (
                "Ethernet".to_owned(),
                "192.168.1.25".parse::<IpAddr>().unwrap(),
                true,
            ),
            (
                "Wi-Fi".to_owned(),
                "192.168.1.88".parse::<IpAddr>().unwrap(),
                true,
            ),
            (
                "Mihomo Wintun".to_owned(),
                "198.18.0.1".parse::<IpAddr>().unwrap(),
                false,
            ),
            (
                "vEthernet (WSL)".to_owned(),
                "172.24.16.1".parse::<IpAddr>().unwrap(),
                false,
            ),
            (
                "Ethernet".to_owned(),
                "240e:3b0:1234::10".parse::<IpAddr>().unwrap(),
                true,
            ),
            (
                "utun7".to_owned(),
                "10.0.0.2".parse::<IpAddr>().unwrap(),
                false,
            ),
        ];

        let inv = classify_interfaces(
            entries,
            Some(Ipv4Addr::new(192, 168, 1, 88)),
            Some("http://127.0.0.1:7890".to_owned()),
        );
        assert_eq!(
            inv.physical_ipv4,
            vec![
                Ipv4Addr::new(192, 168, 1, 88),
                Ipv4Addr::new(192, 168, 1, 25),
            ]
        );
        assert_eq!(
            inv.global_ipv6,
            vec!["240e:3b0:1234::10".parse::<Ipv6Addr>().unwrap()]
        );
        assert!(inv.fake_ip_detected);
        assert!(inv.tun_detected());
        assert_eq!(inv.tun_interfaces, vec!["Mihomo Wintun", "utun7"]);
        assert_eq!(
            pick_physical_bind_ipv4(&inv, Some(Ipv4Addr::new(192, 168, 1, 88))),
            Some(Ipv4Addr::new(192, 168, 1, 88))
        );

        let warn_item = classify_proxy_tun(&inv, false);
        assert_eq!(warn_item.id, "proxy_tun");
        assert_eq!(warn_item.status, "warn");
        assert!(warn_item.detail.contains("Mihomo Wintun"));

        let ok_item = classify_proxy_tun(&inv, true);
        assert_eq!(ok_item.status, "ok");
        assert!(ok_item.detail.contains("物理网卡穿透直连"));
    }

    #[test]
    fn builds_proxy_direct_rules_and_router_ai_prompt() {
        let rules = build_proxy_direct_rules(
            "https://desktop.homedns.net",
            Some("https://desktop.homedns.net:8711"),
        );
        assert!(rules.contains("PROCESS-NAME,yqdesk_flutter.exe,DIRECT"));
        assert!(rules.contains("PROCESS-NAME,yq-service.exe,DIRECT"));
        assert!(rules.contains("PROCESS-NAME,gnb.exe,DIRECT"));
        assert!(rules.contains("IP-CIDR,10.199.0.0/16,DIRECT,no-resolve"));
        assert!(rules.contains("IP-CIDR,107.172.127.175/32,DIRECT,no-resolve"));
        assert!(rules.contains("UDP 9001"));
        assert!(rules.contains("DOMAIN,desktop.homedns.net,DIRECT"));
        assert!(rules.contains("'desktop.homedns.net'"));
        assert!(rules.contains("'+.199.10.in-addr.arpa'"));

        let custom_rules = build_proxy_direct_rules_with_gnb(
            "https://desktop.homedns.net",
            None,
            Some("gnb.example.com/9009"),
        );
        assert!(custom_rules.contains("DOMAIN,gnb.example.com,DIRECT"));
        assert!(custom_rules.contains("UDP 9009"));
        assert!(custom_rules.contains("'gnb.example.com'"));

        let ip_rules = build_proxy_direct_rules("http://107.172.127.175:8710", None);
        assert!(ip_rules.contains("IP-CIDR,107.172.127.175/32,DIRECT,no-resolve"));

        let inv = LocalNetworkInventory {
            physical_ipv4: vec![Ipv4Addr::new(192, 168, 3, 12)],
            global_ipv6: Vec::new(),
            tun_interfaces: vec!["Clash".to_owned()],
            proxy_env: None,
            fake_ip_detected: true,
        };
        let prompt = build_router_ai_prompt("https://desktop.homedns.net", &inv, false, "fair");
        assert!(prompt.contains("desktop.homedns.net"));
        assert!(prompt.contains("Clash"));
        assert!(prompt.contains("IPv6"));
    }
}
