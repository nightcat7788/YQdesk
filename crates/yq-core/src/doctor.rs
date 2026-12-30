//! Client diagnostics use [`probe_intranet`] and the current GNB runtime.
//! Server diagnostics retain [`run_network_doctor`] for local dual-stack,
//! directory `/health`,
//! self-hosted relay TCP handshake RTT, same-port UDP 1380-byte MTU fast-channel
//! echo verification (`YQUDP01\0` / `YQPONG1\0`), and local UDP 48710 LAN
//! discovery socket availability.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iroh::{RelayUrl, SecretKey};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::net::{TcpStream, UdpSocket, lookup_host};

use crate::directory::{Directory, DirectoryError, HttpDirectory};
use crate::discovery::{BEACON_PORT, probe_targets};
use crate::net_iface::{
    LocalNetworkInventory, build_proxy_direct_rules, build_router_ai_prompt, classify_proxy_tun,
    probe_local_network_inventory,
};

/// 8-byte request magic sent on the stateless relay UDP fast-channel probe.
pub const UDP_PROBE_MAGIC: &[u8; 8] = b"YQUDP01\0";
/// 8-byte response magic echoed by `yq-server` on the relay UDP fast-channel port.
pub const UDP_PONG_MAGIC: &[u8; 8] = b"YQPONG1\0";
/// Minimum valid UDP fast-channel probe datagram size (`8B magic + 8B nonce`).
pub const UDP_PROBE_MIN_LEN: usize = 16;
/// Full QUIC-safe MTU UDP probe datagram size (`1380` bytes).
pub const UDP_PROBE_MTU_LEN: usize = 1380;
/// Exact on-wire size of a `YQPONG1\0` response (`8B magic + 8B nonce + u16 be`).
pub const UDP_PONG_LEN: usize = 18;

/// Hard upper bound on a complete 6-item Network Doctor run (`<= 6.5 s`,
/// fast links complete in `< 400 ms` while cross-region TLS links avoid
/// false timeouts).
pub const DOCTOR_MAX_DURATION: Duration = Duration::from_millis(6_500);

const PROBE_HTTP_TIMEOUT: Duration = Duration::from_millis(4_000);
const PROBE_RELAY_API_TIMEOUT: Duration = Duration::from_millis(4_000);
const PROBE_RELAY_TCP_TIMEOUT: Duration = Duration::from_millis(2_000);
const PROBE_RELAY_UDP_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(850);
const PROBE_LAN_BEACON_TIMEOUT: Duration = Duration::from_millis(240);

/// Inputs controlling a single [`run_network_doctor`] diagnostic pass.
#[derive(Clone, Debug)]
pub struct DoctorConfig {
    /// Configured directory server URL (e.g. `https://desktop.homedns.net`), or empty.
    pub server_url: String,
    /// Optional registration code associated with `server_url`.
    pub registration_code: String,
    /// Optional logged-in account session token (`X-YQ-Account`).
    pub account_token: Option<String>,
    /// Local Ed25519 node secret key used to sign `GET /api/v1/relay`.
    pub secret_key: Option<SecretKey>,
    /// Device display name used if one-shot idempotent registration is needed on HTTP 401.
    pub device_name: String,
    /// Platform tag (`"windows"`, `"macos"`, `"linux"`, etc.) for one-shot registration.
    pub platform: String,
    /// Whether LAN discovery is enabled in user settings.
    pub lan_discovery_enabled: bool,
    /// Local UDP LAN beacon port (`48710` by default; overridable in unit tests).
    pub lan_beacon_port: u16,
    /// Whether the user has enabled opt-in physical NIC TUN bypass.
    pub direct_physical_nic: bool,
    /// Overall wall-clock cap, clamped to [`DOCTOR_MAX_DURATION`].
    pub overall_timeout: Duration,
}

impl Default for DoctorConfig {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            registration_code: String::new(),
            account_token: None,
            secret_key: None,
            device_name: "YQdesk".to_owned(),
            platform: std::env::consts::OS.to_owned(),
            lan_discovery_enabled: true,
            lan_beacon_port: BEACON_PORT,
            direct_physical_nic: false,
            overall_timeout: DOCTOR_MAX_DURATION,
        }
    }
}

/// Result of one individual diagnostic item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorItem {
    pub id: String,
    pub label: String,
    /// `"ok" | "warn" | "error"`.
    pub status: String,
    pub latency_ms: u32,
    pub detail: String,
}

/// Aggregated report returned by [`run_network_doctor`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorReport {
    /// `"good" | "fair" | "poor"`.
    pub grade: String,
    pub summary: String,
    pub advice: String,
    pub checked_unix_ms: u64,
    pub items: Vec<DoctorItem>,
    /// Whether an active proxy/VPN TUN interface or Fake-IP route was detected.
    #[serde(default)]
    pub tun_detected: bool,
    /// Plain-language summary of detected TUN / Fake-IP / proxy environment.
    #[serde(default)]
    pub tun_summary: String,
    /// Copy-ready Clash / Mihomo / Surge `DIRECT` rules for this server.
    #[serde(default)]
    pub proxy_rules_snippet: String,
    /// Copy-ready AI prompt for router IPv6/UPnP and proxy bypass setup.
    #[serde(default)]
    pub router_ai_prompt: String,
}

/// Encodes a stateless `YQUDP01\0` UDP probe datagram of `total_len` bytes
/// (`16..=1380`). Returns `None` if `total_len` is outside `16..=1380`.
pub fn encode_udp_probe(nonce: [u8; 8], total_len: usize) -> Option<Vec<u8>> {
    if !(UDP_PROBE_MIN_LEN..=UDP_PROBE_MTU_LEN).contains(&total_len) {
        return None;
    }
    let mut packet = vec![0xA5u8; total_len];
    packet[..8].copy_from_slice(UDP_PROBE_MAGIC);
    packet[8..16].copy_from_slice(&nonce);
    Some(packet)
}

/// Decodes a `YQPONG1\0` 18-byte reply, returning `(nonce, received_len)`.
pub fn decode_udp_pong(buf: &[u8]) -> Option<([u8; 8], u16)> {
    if buf.len() != UDP_PONG_LEN || &buf[..8] != UDP_PONG_MAGIC {
        return None;
    }
    let mut nonce = [0u8; 8];
    nonce.copy_from_slice(&buf[8..16]);
    let received_len = u16::from_be_bytes([buf[16], buf[17]]);
    Some((nonce, received_len))
}

/// Returns `true` if `ip` is a globally routable IPv6 unicast address (`2000::/3`,
/// excluding RFC 3849 `2001:db8::/32` documentation and Teredo `2001:0000::/32`).
pub fn is_global_unicast_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let segs = ip.segments();
    // Global unicast block: 2000::/3 (top 3 bits == 0b001).
    if (segs[0] & 0xe000) != 0x2000 {
        return false;
    }
    // Exclude RFC 3849 documentation prefix 2001:db8::/32 and Teredo 2001:0000::/32.
    if segs[0] == 0x2001 && (segs[1] == 0x0db8 || segs[1] == 0x0000) {
        return false;
    }
    true
}

/// Pure helper classifying local IPv4 / global-unicast IPv6 detection results.
pub fn classify_dual_stack(
    ipv4: Option<Ipv4Addr>,
    global_ipv6: Option<Ipv6Addr>,
    loopback_available: bool,
) -> DoctorItem {
    let (status, detail) = match (ipv4, global_ipv6) {
        (Some(v4), Some(v6)) => (
            "ok",
            format!("IPv4 ({v4}) 与全局单播 IPv6 ({v6}) 双栈均已就绪"),
        ),
        (Some(v4), None) => (
            "ok",
            format!("IPv4 ({v4}) 就绪（未检测到全局单播 IPv6，跨网走 IPv4/中继）"),
        ),
        (None, Some(v6)) => (
            "ok",
            format!("全局单播 IPv6 ({v6}) 就绪（未检测到出站 IPv4 路由）"),
        ),
        (None, None) if loopback_available => (
            "warn",
            "仅检测到本机回环接口，未发现可用的外网/局域网路由".to_owned(),
        ),
        (None, None) => (
            "error",
            "未检测到可用的本机 IPv4 或 IPv6 网络接口".to_owned(),
        ),
    };
    DoctorItem {
        id: "dual_stack".to_owned(),
        label: "本机双栈 (IPv4 / IPv6)".to_owned(),
        status: status.to_owned(),
        latency_ms: 0,
        detail,
    }
}

/// Parses an `http://` or `https://` URL into `(scheme, host_without_brackets, port)`.
pub fn parse_http_url_host_port(raw: &str) -> Result<(&'static str, String, u16), String> {
    let trimmed = raw.trim();
    let (scheme, default_port, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", 443u16, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", 80u16, r)
    } else {
        return Err("仅支持 http:// 或 https:// 地址".to_owned());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("URL 缺少主机名".to_owned());
    }
    if let Some(v6_rest) = authority.strip_prefix('[') {
        let close = v6_rest
            .find(']')
            .ok_or_else(|| "IPv6 地址缺少右括号".to_owned())?;
        let host = &v6_rest[..close];
        if host.is_empty() {
            return Err("IPv6 主机名为空".to_owned());
        }
        let after = &v6_rest[close + 1..];
        let port = if after.is_empty() {
            default_port
        } else if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| "URL 端口号无效".to_owned())?
        } else {
            return Err("IPv6 地址后缀无效".to_owned());
        };
        return Ok((scheme, host.to_owned(), port));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => {
            let parsed = p
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| "URL 端口号无效".to_owned())?;
            (h, parsed)
        }
        _ => (authority, default_port),
    };
    if host.is_empty() {
        return Err("URL 主机名为空".to_owned());
    }
    Ok((scheme, host.to_owned(), port))
}

fn elapsed_ms_nonzero(d: Duration) -> u32 {
    d.as_millis().clamp(1, u32::MAX as u128) as u32
}

fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Runs server diagnostic items concurrently within [`DOCTOR_MAX_DURATION`] and aggregates
/// `grade` (`"good" | "fair" | "poor"`), `summary`, and troubleshooting `advice`.
pub async fn run_network_doctor(cfg: DoctorConfig) -> DoctorReport {
    let cap = if cfg.overall_timeout.is_zero() || cfg.overall_timeout > DOCTOR_MAX_DURATION {
        DOCTOR_MAX_DURATION
    } else {
        cfg.overall_timeout
    };
    let server_configured = !cfg.server_url.trim().is_empty();

    let (items, inv) = match tokio::time::timeout(cap, run_all_probes(&cfg)).await {
        Ok(res) => res,
        Err(_) => {
            let inv = LocalNetworkInventory::default();
            let list = vec![
                probe_dual_stack_sync(),
                DoctorItem {
                    id: "directory".to_owned(),
                    label: "目录服务 (HTTPS)".to_owned(),
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: "网络诊断超时，请求已中止".to_owned(),
                },
                DoctorItem {
                    id: "relay_tcp".to_owned(),
                    label: "自建中继 (TCP)".to_owned(),
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: "中继 TCP 握手探测超时".to_owned(),
                },
                DoctorItem {
                    id: "relay_udp".to_owned(),
                    label: "快速通道 (UDP 1380B)".to_owned(),
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: "UDP 1380B 快速通道探针超时".to_owned(),
                },
                DoctorItem {
                    id: "lan_beacon".to_owned(),
                    label: "局域网发现 (UDP 48710)".to_owned(),
                    status: "warn".to_owned(),
                    latency_ms: 0,
                    detail: "诊断超时跳过局域网信标检测".to_owned(),
                },
                classify_proxy_tun(&inv, cfg.direct_physical_nic),
            ];
            (list, inv)
        }
    };

    let (grade, summary, advice) = summarize_doctor_items(&items, server_configured);
    let udp_ok = items
        .iter()
        .find(|i| i.id == "relay_udp")
        .is_some_and(|i| i.status == "ok");
    let proxy_rules_snippet = build_proxy_direct_rules(&cfg.server_url, None);
    let router_ai_prompt = build_router_ai_prompt(&cfg.server_url, &inv, udp_ok, &grade);
    DoctorReport {
        grade,
        summary,
        advice,
        checked_unix_ms: unix_ms_now(),
        items,
        tun_detected: inv.tun_detected(),
        tun_summary: inv.tun_summary(),
        proxy_rules_snippet,
        router_ai_prompt,
    }
}

/// Local checks shared by the CLI and the desktop client. The caller adds
/// GNB observations from the live runtime after the network probes finish.
pub struct IntranetProbes {
    pub lan_interface: DoctorItem,
    pub lan_beacon: DoctorItem,
    pub directory: DoctorItem,
    pub proxy_tun: DoctorItem,
    pub tun_detected: bool,
}

async fn probe_intranet_directory(server_url: &str) -> DoctorItem {
    let url = server_url.trim();
    if !url.is_empty()
        && !reqwest::Url::parse(url).is_ok_and(|base| {
            matches!(base.scheme(), "http" | "https")
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none()
        })
    {
        return DoctorItem {
            id: "directory".into(),
            label: "目录服务".into(),
            status: "error".into(),
            detail: "请填写不含账号、密码或查询参数的目录服务地址。".into(),
            ..Default::default()
        };
    }
    let mut directory = probe_directory(url).await;
    directory.label = "目录服务".into();
    if directory.status == "error" {
        // reqwest errors can include the complete server URL.
        directory.detail =
            "目录健康检查失败，请核对服务地址、网络登录页和代理设置。已发现的局域网设备仍可尝试直连。".into();
    } else if url.is_empty() {
        directory.detail = "未配置目录服务，无法通过设备号查询对端。".into();
    } else if directory.status == "warn" {
        directory.detail = "目录健康检查响应较慢，耗时不代表会话延迟。".into();
    }
    directory
}

/// Only the public directory health check needs an HTTP request. Checking
/// local routing conditions must not register a device or fetch a relay.
pub async fn probe_intranet(
    server_url: &str,
    discovery_enabled: bool,
    beacon_port: u16,
) -> IntranetProbes {
    let interfaces = tokio::task::spawn_blocking(|| {
        (
            crate::net_iface::local_lan_ipv4().is_some(),
            probe_local_network_inventory(),
        )
    });
    let (interfaces, directory, mut lan_beacon) = tokio::join!(
        tokio::time::timeout(DOCTOR_MAX_DURATION, interfaces),
        probe_intranet_directory(server_url),
        probe_lan_beacon(beacon_port, discovery_enabled),
    );
    if !discovery_enabled && lan_beacon.status == "ok" {
        lan_beacon.status = "warn".into();
        lan_beacon.detail = "本机信标有响应，但当前已关闭局域网发现。".into();
    }
    let mut lan_interface = DoctorItem {
        id: "lan_interface".into(),
        label: "物理局域网 IPv4".into(),
        ..Default::default()
    };
    let mut proxy_tun = DoctorItem {
        id: "proxy_tun".into(),
        label: "代理与虚拟网卡".into(),
        ..Default::default()
    };
    let mut tun_detected = false;
    if let Ok(Ok((has_lan, inv))) = interfaces {
        lan_interface.status = if has_lan { "ok" } else { "warn" }.into();
        lan_interface.detail = if has_lan {
            "物理网卡有局域网地址，连接时仍需核对对端网段。"
        } else {
            "未找到物理局域网 IPv4，请检查网线、无线网络和地址分配。"
        }
        .into();
        // OpenGNB creates a virtual NIC itself. Its presence alone is not
        // a fault, and adapter names or proxy URLs may contain private data.
        tun_detected = inv.tun_detected();
        proxy_tun.status = if inv.fake_ip_detected { "warn" } else { "ok" }.into();
        proxy_tun.detail = if inv.fake_ip_detected {
            "检测到 Fake-IP 地址，请检查代理的局域网和 GNB 分流规则。"
        } else if tun_detected || inv.proxy_env.is_some() {
            "检测到虚拟网卡或代理设置。GNB 也会创建虚拟网卡。"
        } else {
            "未检测到虚拟网卡或代理环境变量。"
        }
        .into();
    } else {
        for item in [&mut lan_interface, &mut proxy_tun] {
            item.status = "warn".into();
            item.detail = "无法读取网卡状态，请重新诊断。".into();
        }
    }
    IntranetProbes {
        lan_interface,
        lan_beacon,
        directory,
        proxy_tun,
        tun_detected,
    }
}

async fn run_all_probes(cfg: &DoctorConfig) -> (Vec<DoctorItem>, LocalNetworkInventory) {
    let dual_fut = tokio::task::spawn_blocking(probe_dual_stack_sync);
    let iface_fut = tokio::task::spawn_blocking(probe_local_network_inventory);
    let dir_fut = probe_directory(&cfg.server_url);
    let relay_fut = probe_relay_pair(cfg);
    let lan_fut = probe_lan_beacon(cfg.lan_beacon_port, cfg.lan_discovery_enabled);

    let (dual_res, iface_res, dir_item, (relay_tcp, relay_udp), lan_item) =
        tokio::join!(dual_fut, iface_fut, dir_fut, relay_fut, lan_fut);

    let dual_item = dual_res.unwrap_or_else(|_| classify_dual_stack(None, None, false));
    let inv = iface_res.unwrap_or_default();
    let tun_item = classify_proxy_tun(&inv, cfg.direct_physical_nic);
    (
        vec![
            dual_item, dir_item, relay_tcp, relay_udp, lan_item, tun_item,
        ],
        inv,
    )
}

fn probe_dual_stack_sync() -> DoctorItem {
    let ipv4 = std::net::UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        .ok()
        .and_then(|sock| {
            sock.connect(SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 1), 443))
                .ok()?;
            match sock.local_addr().ok()?.ip() {
                IpAddr::V4(v4)
                    if !v4.is_loopback() && !v4.is_unspecified() && !v4.is_link_local() =>
                {
                    Some(v4)
                }
                _ => None,
            }
        });

    let global_ipv6 = std::net::UdpSocket::bind(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0))
        .ok()
        .and_then(|sock| {
            let target: Ipv6Addr = "2606:4700:4700::1111".parse().ok()?;
            sock.connect(SocketAddrV6::new(target, 443, 0, 0)).ok()?;
            match sock.local_addr().ok()?.ip() {
                IpAddr::V6(v6) if is_global_unicast_ipv6(v6) => Some(v6),
                _ => None,
            }
        });

    let loopback_ok = std::net::UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).is_ok()
        || std::net::UdpSocket::bind(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0)).is_ok();

    classify_dual_stack(ipv4, global_ipv6, loopback_ok)
}

// The directory returns the literal "ok". A hotel portal can answer with a
// 200 HTML page instead. Bound the body even for chunked responses and only
// keep enough bytes for the expected reply plus optional whitespace.
async fn valid_health_reply(mut response: reqwest::Response) -> bool {
    if response.status() != reqwest::StatusCode::OK {
        return false;
    }
    let mut buf = [0u8; 64];
    let mut used = 0;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= buf.len() - used => {
                buf[used..used + chunk.len()].copy_from_slice(&chunk);
                used += chunk.len();
            }
            Ok(None) => return buf[..used].trim_ascii() == b"ok",
            _ => return false,
        }
    }
}

async fn probe_directory(server_url: &str) -> DoctorItem {
    let label = "目录服务 (HTTPS)".to_owned();
    let base = server_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return DoctorItem {
            id: "directory".to_owned(),
            label,
            status: "warn".to_owned(),
            latency_ms: 0,
            detail: "未配置目录服务器（仅支持局域网直连或连接票据）".to_owned(),
        };
    }
    if parse_http_url_host_port(base).is_err() {
        return DoctorItem {
            id: "directory".to_owned(),
            label,
            status: "error".to_owned(),
            latency_ms: 0,
            detail: format!("服务器地址格式无效：{base}"),
        };
    }
    let client = match Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PROBE_HTTP_TIMEOUT)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return DoctorItem {
                id: "directory".to_owned(),
                label,
                status: "error".to_owned(),
                latency_ms: 0,
                detail: format!("初始化 HTTP 客户端失败：{e}"),
            };
        }
    };
    let url = format!("{base}/health");
    let started = Instant::now();
    match tokio::time::timeout(PROBE_HTTP_TIMEOUT, client.get(&url).send()).await {
        Ok(Ok(resp)) => {
            let status_code = resp.status();
            let healthy = valid_health_reply(resp).await;
            let rtt = elapsed_ms_nonzero(started.elapsed());
            if healthy {
                let status = if rtt > 350 { "warn" } else { "ok" };
                let note = format!("目录服务健康检查通过（HTTP {}）", status_code.as_u16());
                DoctorItem {
                    id: "directory".to_owned(),
                    label,
                    status: status.to_owned(),
                    latency_ms: rtt,
                    detail: note,
                }
            } else {
                DoctorItem {
                    id: "directory".to_owned(),
                    label,
                    status: "error".to_owned(),
                    latency_ms: rtt,
                    detail: format!("目录健康检查响应异常（HTTP {}）", status_code.as_u16()),
                }
            }
        }
        Ok(Err(e)) => DoctorItem {
            id: "directory".to_owned(),
            label,
            status: "error".to_owned(),
            latency_ms: 0,
            detail: format!("无法连接目录服务器 /health：{e}"),
        },
        Err(_) => DoctorItem {
            id: "directory".to_owned(),
            label,
            status: "error".to_owned(),
            latency_ms: 0,
            detail: "目录服务器 /health 请求超时".to_owned(),
        },
    }
}

async fn probe_relay_pair(cfg: &DoctorConfig) -> (DoctorItem, DoctorItem) {
    let tcp_label = "自建中继 (TCP)".to_owned();
    let udp_label = "快速通道 (UDP 1380B)".to_owned();
    let base = cfg.server_url.trim().trim_end_matches('/');

    if base.is_empty() {
        return (
            DoctorItem {
                id: "relay_tcp".to_owned(),
                label: tcp_label,
                status: "warn".to_owned(),
                latency_ms: 0,
                detail: "未配置目录服务器，跨网连接将自动使用公共中继".to_owned(),
            },
            DoctorItem {
                id: "relay_udp".to_owned(),
                label: udp_label,
                status: "warn".to_owned(),
                latency_ms: 0,
                detail: "未配置自建中继，跳过 UDP 1380B 满载探针".to_owned(),
            },
        );
    }

    let Some(secret) = cfg.secret_key.clone() else {
        return (
            DoctorItem {
                id: "relay_tcp".to_owned(),
                label: tcp_label,
                status: "warn".to_owned(),
                latency_ms: 0,
                detail: "缺少本机节点密钥，无法签名查询 /api/v1/relay".to_owned(),
            },
            DoctorItem {
                id: "relay_udp".to_owned(),
                label: udp_label,
                status: "warn".to_owned(),
                latency_ms: 0,
                detail: "未解析出中继地址，跳过 UDP 1380B 探针".to_owned(),
            },
        );
    };

    let dir = match HttpDirectory::new(base, &cfg.registration_code) {
        Ok(d) => d.with_optional_account_token(cfg.account_token.clone()),
        Err(e) => {
            return (
                DoctorItem {
                    id: "relay_tcp".to_owned(),
                    label: tcp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: format!("目录客户端配置错误：{e}"),
                },
                DoctorItem {
                    id: "relay_udp".to_owned(),
                    label: udp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: "因目录配置无效无法探测 UDP 快速通道".to_owned(),
                },
            );
        }
    };

    let relay_query = async {
        match dir.relay(&secret).await {
            Err(DirectoryError::Status(401))
                if !cfg.registration_code.trim().is_empty() || cfg.account_token.is_some() =>
            {
                let name = if cfg.device_name.trim().is_empty() {
                    "YQdesk"
                } else {
                    cfg.device_name.trim()
                };
                let plat = if cfg.platform.trim().is_empty() {
                    std::env::consts::OS
                } else {
                    cfg.platform.trim()
                };
                dir.register(&secret, name, plat, &cfg.registration_code)
                    .await?;
                dir.relay(&secret).await
            }
            other => other,
        }
    };

    let relay_url = match tokio::time::timeout(PROBE_RELAY_API_TIMEOUT, relay_query).await {
        Ok(Ok(Some(url))) if !url.trim().is_empty() => url,
        Ok(Ok(_)) => {
            return (
                DoctorItem {
                    id: "relay_tcp".to_owned(),
                    label: tcp_label,
                    status: "warn".to_owned(),
                    latency_ms: 0,
                    detail: "服务端未启用自建中继，跨网将自动回退公共中继".to_owned(),
                },
                DoctorItem {
                    id: "relay_udp".to_owned(),
                    label: udp_label,
                    status: "warn".to_owned(),
                    latency_ms: 0,
                    detail: "服务端未返回自建中继端口，跳过 UDP 1380B 探针".to_owned(),
                },
            );
        }
        Ok(Err(DirectoryError::Status(401))) => {
            return (
                DoctorItem {
                    id: "relay_tcp".to_owned(),
                    label: tcp_label,
                    status: "warn".to_owned(),
                    latency_ms: 0,
                    detail: "设备尚未完成目录鉴权（HTTP 401），请检查注册码或稍后重试".to_owned(),
                },
                DoctorItem {
                    id: "relay_udp".to_owned(),
                    label: udp_label,
                    status: "warn".to_owned(),
                    latency_ms: 0,
                    detail: "等待目录鉴权通过后可探测自建中继 UDP 快速通道".to_owned(),
                },
            );
        }
        Ok(Err(e)) => {
            return (
                DoctorItem {
                    id: "relay_tcp".to_owned(),
                    label: tcp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: format!("查询 /api/v1/relay 失败：{e}"),
                },
                DoctorItem {
                    id: "relay_udp".to_owned(),
                    label: udp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: "无法获取中继地址，UDP 快速通道不可用".to_owned(),
                },
            );
        }
        Err(_) => {
            return (
                DoctorItem {
                    id: "relay_tcp".to_owned(),
                    label: tcp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: "查询 /api/v1/relay 超时（> 4.0s）".to_owned(),
                },
                DoctorItem {
                    id: "relay_udp".to_owned(),
                    label: udp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: "获取中继地址超时，跳过 UDP 探针".to_owned(),
                },
            );
        }
    };

    if RelayUrl::from_str(relay_url.trim()).is_err() {
        return (
            DoctorItem {
                id: "relay_tcp".to_owned(),
                label: tcp_label,
                status: "error".to_owned(),
                latency_ms: 0,
                detail: format!("服务端返回的中继地址无效：{relay_url}"),
            },
            DoctorItem {
                id: "relay_udp".to_owned(),
                label: udp_label,
                status: "error".to_owned(),
                latency_ms: 0,
                detail: "中继地址格式无效".to_owned(),
            },
        );
    }

    let (_, host, port) = match parse_http_url_host_port(&relay_url) {
        Ok(parts) => parts,
        Err(err) => {
            return (
                DoctorItem {
                    id: "relay_tcp".to_owned(),
                    label: tcp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: format!("解析中继地址失败：{err}"),
                },
                DoctorItem {
                    id: "relay_udp".to_owned(),
                    label: udp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: format!("解析中继端口失败：{err}"),
                },
            );
        }
    };

    let addrs: Vec<SocketAddr> = match tokio::time::timeout(
        Duration::from_millis(800),
        lookup_host((host.as_str(), port)),
    )
    .await
    {
        Ok(Ok(iter)) => iter.collect(),
        Ok(Err(e)) => {
            return (
                DoctorItem {
                    id: "relay_tcp".to_owned(),
                    label: tcp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: format!("中继域名解析失败（{host}:{port}）：{e}"),
                },
                DoctorItem {
                    id: "relay_udp".to_owned(),
                    label: udp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: format!("中继域名解析失败（{host}:{port}）"),
                },
            );
        }
        Err(_) => {
            return (
                DoctorItem {
                    id: "relay_tcp".to_owned(),
                    label: tcp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: format!("中继域名解析超时（{host}:{port}）"),
                },
                DoctorItem {
                    id: "relay_udp".to_owned(),
                    label: udp_label,
                    status: "error".to_owned(),
                    latency_ms: 0,
                    detail: format!("中继域名解析超时（{host}:{port}）"),
                },
            );
        }
    };

    if addrs.is_empty() {
        return (
            DoctorItem {
                id: "relay_tcp".to_owned(),
                label: tcp_label,
                status: "error".to_owned(),
                latency_ms: 0,
                detail: format!("中继主机无可用 IP 记录（{host}:{port}）"),
            },
            DoctorItem {
                id: "relay_udp".to_owned(),
                label: udp_label,
                status: "error".to_owned(),
                latency_ms: 0,
                detail: format!("中继主机无可用 IP 记录（{host}:{port}）"),
            },
        );
    }

    let display_endpoint = format!("{host}:{port}");
    tokio::join!(
        probe_relay_tcp_addrs(&addrs, &display_endpoint),
        probe_relay_udp_addrs(&addrs, &display_endpoint)
    )
}

async fn probe_relay_tcp_addrs(addrs: &[SocketAddr], endpoint_label: &str) -> DoctorItem {
    let label = "自建中继 (TCP)".to_owned();
    let started = Instant::now();
    match tokio::time::timeout(PROBE_RELAY_TCP_TIMEOUT, TcpStream::connect(addrs)).await {
        Ok(Ok(stream)) => {
            let rtt = elapsed_ms_nonzero(started.elapsed());
            drop(stream);
            let status = if rtt > 280 { "warn" } else { "ok" };
            DoctorItem {
                id: "relay_tcp".to_owned(),
                label,
                status: status.to_owned(),
                latency_ms: rtt,
                detail: format!("自建中继 {endpoint_label} TCP 握手正常（公共中继热备已就绪）"),
            }
        }
        Ok(Err(e)) => DoctorItem {
            id: "relay_tcp".to_owned(),
            label,
            status: "error".to_owned(),
            latency_ms: 0,
            detail: format!("自建中继 {endpoint_label} TCP 连接失败：{e}"),
        },
        Err(_) => DoctorItem {
            id: "relay_tcp".to_owned(),
            label,
            status: "error".to_owned(),
            latency_ms: 0,
            detail: format!("自建中继 {endpoint_label} TCP 握手超时（> 1.3s）"),
        },
    }
}

fn select_udp_family_candidates(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut out = Vec::with_capacity(2);
    if let Some(&first) = addrs.first() {
        out.push(first);
        if let Some(&alt_family) = addrs.iter().find(|a| a.is_ipv4() != first.is_ipv4()) {
            out.push(alt_family);
        } else if let Some(&second) = addrs.iter().skip(1).find(|&&a| a != first) {
            out.push(second);
        }
    }
    out
}

async fn probe_relay_udp_addrs(addrs: &[SocketAddr], endpoint_label: &str) -> DoctorItem {
    let label = "快速通道 (UDP 1380B)".to_owned();
    let candidates = select_udp_family_candidates(addrs);
    let per_attempt_timeout = if candidates.len() > 1 {
        Duration::from_millis(360)
    } else {
        PROBE_RELAY_UDP_ATTEMPT_TIMEOUT
    };

    let mut last_sock_err: Option<String> = None;
    let mut buf = [0u8; 64];

    for target in candidates {
        let bind_addr = match target {
            SocketAddr::V4(_) => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
            SocketAddr::V6(_) => SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0)),
        };
        let sock = match UdpSocket::bind(bind_addr).await {
            Ok(s) => s,
            Err(e) => {
                last_sock_err = Some(format!("创建本地 UDP 探测套接字失败：{e}"));
                continue;
            }
        };
        if let Err(e) = sock.connect(target).await {
            last_sock_err = Some(format!("连接中继 UDP 目标 {target} 失败：{e}"));
            continue;
        }
        last_sock_err = None;

        for _attempt in 0..2 {
            let mut nonce = [0u8; 8];
            if getrandom::getrandom(&mut nonce).is_err() {
                nonce = *b"YQDOCTOR";
            }
            let Some(packet) = encode_udp_probe(nonce, UDP_PROBE_MTU_LEN) else {
                break;
            };
            let started = Instant::now();
            if sock.send(&packet).await.is_err() {
                continue;
            }
            let deadline = Instant::now() + per_attempt_timeout;
            while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
                match tokio::time::timeout(rem, sock.recv(&mut buf)).await {
                    Ok(Ok(n)) => {
                        let Some((echo_nonce, received_len)) = decode_udp_pong(&buf[..n]) else {
                            continue;
                        };
                        if echo_nonce != nonce {
                            continue;
                        }
                        let rtt = elapsed_ms_nonzero(started.elapsed());
                        if usize::from(received_len) == UDP_PROBE_MTU_LEN {
                            let status = if rtt > 280 { "warn" } else { "ok" };
                            return DoctorItem {
                                id: "relay_udp".to_owned(),
                                label,
                                status: status.to_owned(),
                                latency_ms: rtt,
                                detail: format!(
                                    "中继 {endpoint_label} UDP 1380B 满载探针无损回显（实收 {received_len} B）"
                                ),
                            };
                        }
                        return DoctorItem {
                            id: "relay_udp".to_owned(),
                            label,
                            status: "warn".to_owned(),
                            latency_ms: rtt,
                            detail: format!(
                                "收到响应但有效长度异常（实收 {received_len}/1380 B），链路可能存在低 MTU 截断"
                            ),
                        };
                    }
                    Ok(Err(_)) | Err(_) => break,
                }
            }
        }
    }

    if let Some(err_detail) = last_sock_err {
        return DoctorItem {
            id: "relay_udp".to_owned(),
            label,
            status: "error".to_owned(),
            latency_ms: 0,
            detail: err_detail,
        };
    }

    DoctorItem {
        id: "relay_udp".to_owned(),
        label,
        status: "warn".to_owned(),
        latency_ms: 0,
        detail: format!(
            "中继 {endpoint_label} UDP 1380B 探针未收到回显（可能是防火墙未放行同端口 UDP 或链路丢弃大包）"
        ),
    }
}

async fn probe_lan_beacon(port: u16, lan_discovery_enabled: bool) -> DoctorItem {
    let label = format!("局域网发现 (UDP {port})");
    let effective_port = if port == 0 { BEACON_PORT } else { port };
    let bind_target = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, effective_port));

    match UdpSocket::bind(bind_target).await {
        Ok(sock) => {
            let bcast_ok = sock.set_broadcast(true).is_ok();
            drop(sock);
            if !bcast_ok {
                DoctorItem {
                    id: "lan_beacon".to_owned(),
                    label,
                    status: "warn".to_owned(),
                    latency_ms: 0,
                    detail: format!("UDP {effective_port} 可绑定，但系统拒绝启用广播权限"),
                }
            } else if !lan_discovery_enabled {
                DoctorItem {
                    id: "lan_beacon".to_owned(),
                    label,
                    status: "warn".to_owned(),
                    latency_ms: 0,
                    detail: format!(
                        "UDP {effective_port} 套接字可用（当前已在网络设置中关闭局域网发现）"
                    ),
                }
            } else {
                DoctorItem {
                    id: "lan_beacon".to_owned(),
                    label,
                    status: "ok".to_owned(),
                    latency_ms: 0,
                    detail: format!("UDP {effective_port} 局域网广播与发现套接字就绪"),
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            // In a live YQdesk instance, `controlled_host` or `yq-service --agent`
            // already binds `0.0.0.0:48710`. Verify responsiveness via a signed
            // loopback probe before flagging a port conflict.
            let loopback_target =
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, effective_port));
            let started = Instant::now();
            let live_reply = probe_targets(
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
                &[loopback_target],
                PROBE_LAN_BEACON_TIMEOUT,
                None,
            )
            .await;
            if let Ok(found) = live_reply
                && !found.is_empty()
            {
                let rtt = elapsed_ms_nonzero(started.elapsed());
                return DoctorItem {
                    id: "lan_beacon".to_owned(),
                    label,
                    status: "ok".to_owned(),
                    latency_ms: rtt,
                    detail: format!(
                        "本机 YQdesk 局域网信标监听活跃（UDP {effective_port} Ed25519 验签响应正常）"
                    ),
                };
            }
            DoctorItem {
                id: "lan_beacon".to_owned(),
                label,
                status: "warn".to_owned(),
                latency_ms: 0,
                detail: if lan_discovery_enabled {
                    format!(
                        "UDP {effective_port} 已被本机待机服务或其他程序绑定（主动扫描仍可使用随机端口）"
                    )
                } else {
                    format!("局域网发现已关闭（UDP {effective_port} 当前处于占用状态）")
                },
            }
        }
        Err(e) => DoctorItem {
            id: "lan_beacon".to_owned(),
            label,
            status: "error".to_owned(),
            latency_ms: 0,
            detail: format!("绑定 UDP {effective_port} 失败：{e}"),
        },
    }
}

/// Computes `(grade, summary, advice)` from the 5 completed [`DoctorItem`]s.
pub fn summarize_doctor_items(
    items: &[DoctorItem],
    server_configured: bool,
) -> (String, String, String) {
    let find = |id: &str| items.iter().find(|i| i.id == id);
    let dual = find("dual_stack")
        .map(|i| i.status.as_str())
        .unwrap_or("error");
    let dir = find("directory")
        .map(|i| i.status.as_str())
        .unwrap_or("error");
    let tcp = find("relay_tcp")
        .map(|i| i.status.as_str())
        .unwrap_or("error");
    let udp = find("relay_udp")
        .map(|i| i.status.as_str())
        .unwrap_or("error");
    let lan = find("lan_beacon")
        .map(|i| i.status.as_str())
        .unwrap_or("warn");

    if dual == "error" {
        return (
            "poor".to_owned(),
            "本机网络接口不可用，无法建立局域网或跨网连接".to_owned(),
            "请检查网卡驱动、Wi-Fi/以太网连接状态及操作系统防火墙策略。".to_owned(),
        );
    }

    if !server_configured {
        if lan == "error" {
            return (
                "poor".to_owned(),
                "未配置自建服务器且局域网发现套接字异常".to_owned(),
                "请检查系统防火墙对 UDP 48710 的限制，或在上方配置自建目录与中继服务器。"
                    .to_owned(),
            );
        }
        return (
            "fair".to_owned(),
            "当前为纯局域网 / 票据连接模式，未配置自建目录与中继服务器".to_owned(),
            "同网段设备可直接高速发现直连；填入自建服务器地址可启用设备列表与私有中继加速。"
                .to_owned(),
        );
    }

    if dir == "error" {
        return (
            "poor".to_owned(),
            "无法连通目录服务器，跨网设备在线同步与自建中继解析不可用".to_owned(),
            "请核对服务器地址、HTTPS 证书/反向代理连通性及本机出站网络；离线期间仍可使用局域网直连或公共票据。"
                .to_owned(),
        );
    }

    if tcp == "error" {
        return (
            "poor".to_owned(),
            "目录服务可达，但自建中继 TCP 端口连接失败".to_owned(),
            "请检查自建服务器中继端口（默认 8711/TCP）是否已启动并在云服务器安全组/防火墙放行；建连时将自动回退公共中继。"
                .to_owned(),
        );
    }

    if dir == "ok" && tcp == "ok" && udp == "ok" {
        let tun_warn = find("proxy_tun").is_some_and(|i| i.status == "warn");
        let advice = if tun_warn {
            "自建中继与 UDP 1380B 畅通，但检测到代理 TUN 虚拟网卡：若直连被迫走中继，建议开启「物理网卡穿透直连」或一键复制代理 DIRECT 规则。"
                .to_owned()
        } else if lan != "ok" {
            "自建中继与 UDP 1380B 快速通道全部畅通；如需同网段零配置直连，建议开启局域网发现并放行 UDP 48710。"
                .to_owned()
        } else {
            "全链路直连、自建中继优先热备、BBRv3 与 1380B MTU 快速通道均处于最佳状态。".to_owned()
        };
        return (
            "good".to_owned(),
            "全链路网络状态优秀，自建中继与 UDP 1380B 快速通道畅通".to_owned(),
            advice,
        );
    }

    let advice = if udp != "ok" && tcp == "ok" {
        "自建 TCP 中继可用但 UDP 1380B 探针受限：请确认服务器安全组已同步放行中继同端口 UDP（如 8711/UDP），并排查本地 VPN/隧道 MTU 设置。"
            .to_owned()
    } else if tcp == "warn" {
        "请确认设备已完成注册鉴权且服务端已开启内嵌中继；若无自建中继，系统将自动使用公共中继兜底。"
            .to_owned()
    } else {
        "当前链路存在高延迟或局部告警，系统已自动启用 BBRv3 拥塞控制与动态 FEC 前向纠错保障流畅度。"
            .to_owned()
    };

    (
        "fair".to_owned(),
        "基础远控链路可用，部分加速通道受限或延迟偏高".to_owned(),
        advice,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn client_health_check_does_not_transmit_credentials_or_request_relay_info() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap();
        for url in [
            format!("http://private:secret@{host}"),
            format!("http://{host}/?token=secret"),
        ] {
            let item = probe_intranet_directory(&url).await;
            assert_eq!(item.status, "error");
            assert!(!item.detail.contains("secret"));
        }
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                assert!(bytes.len() < 8192);
                bytes.push(socket.read_u8().await.unwrap());
            }
            let request = String::from_utf8(bytes).unwrap().to_lowercase();
            assert!(request.starts_with("get /health http/1.1\r\n"));
            assert!(!request.contains("authorization:"));
            assert!(!request.contains("x-yq-"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
        });
        let port = UdpSocket::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let probes = probe_intranet(&format!("http://{host}"), true, port).await;
        assert_eq!(probes.directory.status, "ok");
        assert_eq!(probes.lan_beacon.status, "ok");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn directory_rejects_login_pages_redirects_and_oversized_chunked_replies() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let chunked = "200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        for (reply, expected) in [
            (
                "200 OK\r\nContent-Length: 6\r\n\r\n<html>".to_owned(),
                "error",
            ),
            (
                "302 Found\r\nLocation: /portal\r\nContent-Length: 2\r\n\r\nok".to_owned(),
                "error",
            ),
            (
                format!("{chunked}2\r\nok\r\n40\r\n{}\r\n0\r\n\r\n", " ".repeat(64)),
                "error",
            ),
            (format!("{chunked}1\r\no\r\n1\r\nk\r\n0\r\n\r\n"), "ok"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let host = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                while !bytes.ends_with(b"\r\n\r\n") {
                    assert!(bytes.len() < 8192);
                    bytes.push(socket.read_u8().await.unwrap());
                }
                assert!(bytes.starts_with(b"GET /health HTTP/1.1\r\n"));
                socket
                    .write_all(format!("HTTP/1.1 {reply}").as_bytes())
                    .await
                    .unwrap();
                listener
            });
            let item = probe_intranet_directory(&format!("http://{host}")).await;
            let listener = server.await.unwrap();
            assert_eq!(item.status, expected);
            assert!(!item.detail.contains("127.0.0.1"));
            // A followed redirect would already have a second request queued.
            assert_eq!(
                listener.into_std().unwrap().accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }

    #[test]
    fn udp_probe_and_pong_wire_codec_validates_bounds_and_magic() {
        let nonce = *b"12345678";
        assert!(encode_udp_probe(nonce, 15).is_none());
        assert!(encode_udp_probe(nonce, 1381).is_none());

        let min_pkt = encode_udp_probe(nonce, UDP_PROBE_MIN_LEN).unwrap();
        assert_eq!(min_pkt.len(), 16);
        assert_eq!(&min_pkt[..8], UDP_PROBE_MAGIC);
        assert_eq!(&min_pkt[8..16], &nonce);

        let mtu_pkt = encode_udp_probe(nonce, UDP_PROBE_MTU_LEN).unwrap();
        assert_eq!(mtu_pkt.len(), 1380);

        let mut pong = [0u8; UDP_PONG_LEN];
        pong[..8].copy_from_slice(UDP_PONG_MAGIC);
        pong[8..16].copy_from_slice(&nonce);
        pong[16..18].copy_from_slice(&(1380u16).to_be_bytes());
        assert_eq!(decode_udp_pong(&pong), Some((nonce, 1380)));

        assert!(decode_udp_pong(&pong[..17]).is_none());
        let mut bad_magic = pong;
        bad_magic[0] = b'X';
        assert!(decode_udp_pong(&bad_magic).is_none());
    }

    #[test]
    fn global_unicast_ipv6_filters_link_local_ula_doc_and_teredo() {
        assert!(is_global_unicast_ipv6(
            "2606:4700:4700::1111".parse().unwrap()
        ));
        assert!(is_global_unicast_ipv6("240e:97c:2f:1::a".parse().unwrap()));
        assert!(!is_global_unicast_ipv6("::1".parse().unwrap()));
        assert!(!is_global_unicast_ipv6("fe80::1".parse().unwrap()));
        assert!(!is_global_unicast_ipv6("fd00::1".parse().unwrap()));
        assert!(!is_global_unicast_ipv6("2001:db8::1".parse().unwrap()));
        assert!(!is_global_unicast_ipv6(
            "2001:0000:4136:e378::1".parse().unwrap()
        ));
    }

    #[test]
    fn url_parser_extracts_scheme_host_and_port() {
        assert_eq!(
            parse_http_url_host_port("https://desktop.homedns.net").unwrap(),
            ("https", "desktop.homedns.net".to_owned(), 443)
        );
        assert_eq!(
            parse_http_url_host_port("http://127.0.0.1:8711/").unwrap(),
            ("http", "127.0.0.1".to_owned(), 8711)
        );
        assert_eq!(
            parse_http_url_host_port("http://[::1]:18711/relay").unwrap(),
            ("http", "::1".to_owned(), 18711)
        );
        assert!(parse_http_url_host_port("ftp://example.com").is_err());
    }

    #[test]
    fn grading_summary_covers_good_fair_and_poor() {
        let mk = |id: &str, status: &str| DoctorItem {
            id: id.to_owned(),
            label: id.to_owned(),
            status: status.to_owned(),
            latency_ms: 5,
            detail: String::new(),
        };
        let all_ok = vec![
            mk("dual_stack", "ok"),
            mk("directory", "ok"),
            mk("relay_tcp", "ok"),
            mk("relay_udp", "ok"),
            mk("lan_beacon", "ok"),
        ];
        let (g, _, _) = summarize_doctor_items(&all_ok, true);
        assert_eq!(g, "good");

        let udp_blocked = vec![
            mk("dual_stack", "ok"),
            mk("directory", "ok"),
            mk("relay_tcp", "ok"),
            mk("relay_udp", "warn"),
            mk("lan_beacon", "ok"),
        ];
        let (g2, _, advice2) = summarize_doctor_items(&udp_blocked, true);
        assert_eq!(g2, "fair");
        assert!(advice2.contains("UDP"));

        let dir_down = vec![
            mk("dual_stack", "ok"),
            mk("directory", "error"),
            mk("relay_tcp", "error"),
            mk("relay_udp", "error"),
            mk("lan_beacon", "ok"),
        ];
        let (g3, _, _) = summarize_doctor_items(&dir_down, true);
        assert_eq!(g3, "poor");

        let mut with_tun_warn = all_ok.clone();
        with_tun_warn.push(mk("proxy_tun", "warn"));
        let (g4, _, advice4) = summarize_doctor_items(&with_tun_warn, true);
        assert_eq!(g4, "good");
        assert!(advice4.contains("TUN"));
    }

    #[tokio::test]
    async fn udp_probe_falls_back_across_deduplicated_address_families() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let live_v4 = server.local_addr().unwrap();
        let echo = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            if let Ok((len, peer)) = server.recv_from(&mut buf).await
                && len >= 16
                && &buf[..8] == UDP_PROBE_MAGIC
            {
                let mut reply = [0u8; UDP_PONG_LEN];
                reply[..8].copy_from_slice(UDP_PONG_MAGIC);
                reply[8..16].copy_from_slice(&buf[8..16]);
                reply[16..18].copy_from_slice(&(len as u16).to_be_bytes());
                let _ = server.send_to(&reply, peer).await;
            }
        });

        // Dead IPv6 candidate first, followed by live IPv4 responder.
        let dead_v6: SocketAddr = "[::1]:9".parse().unwrap();
        let candidates = select_udp_family_candidates(&[dead_v6, live_v4]);
        assert_eq!(candidates, vec![dead_v6, live_v4]);

        let item = probe_relay_udp_addrs(&[dead_v6, live_v4], "dual-stack-test").await;
        assert_eq!(
            item.status, "ok",
            "expected fallback to IPv4 responder: {item:?}"
        );
        assert!(item.detail.contains("1380"));
        let _ = echo.await;
    }
}
