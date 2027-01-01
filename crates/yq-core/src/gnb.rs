//! OpenGNB (`gnb`) virtual P2P overlay core types, room-proof hashing,
//! CLI argument whitelist validators, `gnb_ctl` status parser, and custom
//! `conf/<NodeID>` configuration directory validator.
//!
//! GPLv3 isolation boundary: YQdesk NEVER links any OpenGNB C source code.
//! All interaction with `gnb.exe` and `gnb_ctl.exe` happens strictly across
//! external OS child processes and text stdout parsing.

use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Default zero-traffic `gnb -P -l 9001` Public Index service address.
pub const DEFAULT_GNB_INDEX_ADDR: &str = "107.172.127.175/9001";

/// Default `/16` virtual subnet mask used for account (`10.199.0.x`) and
/// room (`10.199.1.x`) overlays.
pub const DEFAULT_GNB_NETMASK: &str = "255.255.0.0";

/// Default local UDP listen port passed to `gnb.exe -l <port>` in Lite mode.
pub const DEFAULT_GNB_LISTEN_PORT: u16 = 9002;

/// GNB default 32-bit crypto passcode (`0xFFFCFFFE`) in lowercase hex.
pub const DEFAULT_GNB_WIRE_PASSCODE_HEX: &str = "fffcfffe";

/// Operating mode of the OpenGNB virtual overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GnbMode {
    /// Zero-config mesh across all devices bound to the same YQdesk account (`10.199.0.x`).
    #[default]
    Account,
    /// Ad-hoc mesh scoped by `(room_id, SHA256("yq-gnb-room:" + room_id + ":" + passcode))` (`10.199.1.x`).
    Room,
    /// Power-user standard GNB configuration directory (`conf/<NodeID>/{node.conf,route.conf,...}`).
    CustomConf,
}

impl GnbMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Room => "room",
            Self::CustomConf => "custom_conf",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "account" => Some(Self::Account),
            "room" => Some(Self::Room),
            "custom_conf" | "customconf" => Some(Self::CustomConf),
            _ => None,
        }
    }
}

/// One member node inside an account or room GNB virtual overlay pool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GnbMeshPeer {
    #[serde(alias = "node_id")]
    pub node_id: u64,
    #[serde(alias = "virtual_ip")]
    pub virtual_ip: String,
    #[serde(
        default,
        alias = "public_key",
        alias = "device_public_key",
        alias = "devicePublicKey"
    )]
    pub public_key: String,
    #[serde(default, alias = "short_id")]
    pub short_id: String,
    #[serde(default, alias = "device_name", alias = "deviceName", alias = "label")]
    pub name: String,
}

/// Coordinated virtual IP & full mesh route lease returned by
/// `POST /api/v1/gnb/account` and `POST /api/v1/gnb/room`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GnbMeshLease {
    #[serde(alias = "node_id")]
    pub node_id: u64,
    #[serde(alias = "virtual_ip")]
    pub virtual_ip: String,
    #[serde(default = "default_gnb_netmask")]
    pub netmask: String,
    #[serde(alias = "node_route")]
    pub node_route: String,
    #[serde(alias = "index_addr")]
    pub index_addr: String,
    /// Persistent 8-hex account mesh passcode (empty on `/gnb/room` where the
    /// server never receives or stores the room passcode).
    #[serde(default)]
    pub passcode: String,
    #[serde(default, alias = "members")]
    pub peers: Vec<GnbMeshPeer>,
}

fn default_gnb_netmask() -> String {
    DEFAULT_GNB_NETMASK.to_owned()
}

impl std::fmt::Debug for GnbMeshLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted = if self.passcode.is_empty() {
            ""
        } else {
            "<redacted>"
        };
        f.debug_struct("GnbMeshLease")
            .field("node_id", &self.node_id)
            .field("virtual_ip", &self.virtual_ip)
            .field("netmask", &self.netmask)
            .field("node_route", &self.node_route)
            .field("index_addr", &self.index_addr)
            .field("passcode", &redacted)
            .field("peers", &self.peers)
            .finish()
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

/// Computes `SHA256("yq-gnb-room:" + room_id + ":" + passcode)` as a 64-char
/// lowercase hex digest so plaintext room passcodes never leave the client.
pub fn compute_gnb_room_proof(room_id: &str, passcode: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"yq-gnb-room:");
    hasher.update(room_id.as_bytes());
    hasher.update(b":");
    hasher.update(passcode.as_bytes());
    hex_lower(&hasher.finalize())
}

/// Derives a safe 8-char lowercase hex wire passcode for `gnb.exe -p <hex>`:
/// - Empty input -> [`DEFAULT_GNB_WIRE_PASSCODE_HEX`] (`"fffcfffe"`).
/// - Input that is already an 8-digit hex value (with optional `0x` prefix) is
///   lowercased as-is for compatibility with standalone `gnb.exe -p` peers.
/// - Arbitrary human passphrases are deterministically hashed via SHA-256 to
///   8 lowercase hex digits, preventing CLI option injection and 4-byte ASCII
///   truncation inside `gnb_build_passcode`.
pub fn derive_gnb_wire_passcode_hex(passcode: &str) -> String {
    let trimmed = passcode.trim();
    if trimmed.is_empty() {
        return DEFAULT_GNB_WIRE_PASSCODE_HEX.to_owned();
    }
    let hex_candidate = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex_candidate.len() == 8 && hex_candidate.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex_candidate.to_ascii_lowercase();
    }
    let mut hasher = Sha256::new();
    hasher.update(b"yq-gnb-wire-pass:");
    hasher.update(trimmed.as_bytes());
    let digest = hasher.finalize();
    hex_lower(&digest[..4])
}

/// Validates a room identifier: `1..=32` safe ASCII characters
/// (`[A-Za-z0-9._-]`), never starting with `-`.
pub fn validate_gnb_room_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err("房间号长度须在 1~32 个字符之间".to_owned());
    }
    if trimmed.starts_with('-') {
        return Err("房间号不能以 '-' 开头".to_owned());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("房间号仅允许字母、数字、'-'、'_' 或 '.'".to_owned());
    }
    Ok(trimmed.to_owned())
}

/// Validates a `room_proof`: must be an exact 64-character ASCII hex digest.
pub fn validate_gnb_room_proof(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("无效的房间凭证摘要（须为 64 位十六进制 SHA-256）".to_owned());
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Validates a GNB node UUID64 (`1..=999_999_999`).
pub fn validate_gnb_node_id(node_id: u64) -> Result<u64, String> {
    if node_id == 0 || node_id > 999_999_999 {
        return Err(format!("无效的 GNB 节点编号：{node_id}"));
    }
    Ok(node_id)
}

/// Strictly validates a GNB `-p` passcode argument: rejects `-` prefixes or
/// non-hex characters, requiring `1..=8` ASCII hex digits.
pub fn validate_gnb_passcode_hex(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_GNB_WIRE_PASSCODE_HEX.to_owned());
    }
    if trimmed.starts_with('-') {
        return Err("GNB 口令参数不能以 '-' 开头".to_owned());
    }
    let hex_part = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex_part.is_empty() || hex_part.len() > 8 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("GNB 传输口令必须为 1~8 位十六进制字符".to_owned());
    }
    Ok(hex_part.to_ascii_lowercase())
}

/// Validates and canonicalizes a GNB `-I` Public Index address string
/// (comma-separated `<host>/<port>` items; `<host>:<port>` and `[ipv6]:port`
/// are normalized to `<host>/<port>`). Rejects option-injection prefixes (`-`),
/// whitespace, control characters, and out-of-range ports.
pub fn normalize_and_validate_gnb_index_addr(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_GNB_INDEX_ADDR.to_owned());
    }
    if trimmed.len() > 256 {
        return Err("Index 寻址服地址过长".to_owned());
    }
    if trimmed.starts_with('-') {
        return Err("Index 寻址服地址不能以 '-' 开头".to_owned());
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("Index 寻址服地址包含非法空白或控制字符".to_owned());
    }

    let mut normalized_items = Vec::new();
    for item in trimmed.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if item.starts_with('-') {
            return Err("Index 寻址服条目不能以 '-' 开头".to_owned());
        }
        let (host, port_str) = if let Some((h, p)) = item.rsplit_once('/') {
            (h.trim_start_matches('[').trim_end_matches(']'), p)
        } else if let Some(rest) = item.strip_prefix('[') {
            let (h, p) = rest
                .split_once("]:")
                .ok_or_else(|| format!("无效的 IPv6 Index 地址：{item}"))?;
            (h, p)
        } else if let Some((h, p)) = item.rsplit_once(':') {
            if h.contains(':') {
                return Err(format!("IPv6 Index 地址请使用 <ipv6>/<port> 格式：{item}"));
            }
            (h, p)
        } else {
            return Err(format!(
                "Index 地址缺少端口（示例 107.172.127.175/9001）：{item}"
            ));
        };

        let port: u16 = port_str
            .parse()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| format!("Index 端口无效：{port_str}"))?;

        if host.is_empty() || host.len() > 128 || host.starts_with('-') {
            return Err(format!("Index 主机地址无效：{host}"));
        }
        let valid_host = host.parse::<IpAddr>().is_ok()
            || (host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                && host.bytes().any(|b| b.is_ascii_alphabetic()));
        if !valid_host {
            return Err(format!("Index 主机地址格式无效：{host}"));
        }
        normalized_items.push(format!("{host}/{port}"));
    }

    if normalized_items.is_empty() {
        return Err("Index 寻址服地址不能为空".to_owned());
    }
    Ok(normalized_items.join(","))
}

/// Resolves any domain-name entries in a validated `index_addr` (`host/port`)
/// into numeric `ip/port` entries because `gnb.exe` Lite mode (`setup_node_address`)
/// skips un-resolved domain strings. Numeric IP entries are preserved verbatim.
pub fn resolve_gnb_index_addr_for_cli(validated_index_addr: &str) -> String {
    let mut out = Vec::new();
    for item in validated_index_addr.split(',') {
        let Some((host, port_str)) = item.rsplit_once('/') else {
            continue;
        };
        let Ok(port) = port_str.parse::<u16>() else {
            continue;
        };
        if host.parse::<IpAddr>().is_ok() {
            out.push(format!("{host}/{port}"));
            continue;
        }
        if let Ok(addrs) = (host, port).to_socket_addrs() {
            let mut picked_v4 = None;
            let mut picked_any = None;
            for sock in addrs {
                if picked_any.is_none() {
                    picked_any = Some(sock.ip());
                }
                if let IpAddr::V4(v4) = sock.ip() {
                    picked_v4 = Some(IpAddr::V4(v4));
                    break;
                }
            }
            if let Some(ip) = picked_v4.or(picked_any) {
                out.push(format!("{ip}/{port}"));
            }
        }
    }
    if out.is_empty() {
        DEFAULT_GNB_INDEX_ADDR.to_owned()
    } else {
        out.join(",")
    }
}

/// One parsed `<node_id>|<virtual_ip>|<netmask>` entry in a GNB route table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GnbRouteEntry {
    pub node_id: u64,
    pub virtual_ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
}

/// Strictly validates and canonicalizes a GNB `-r` `node_route` string
/// (`"1001|10.199.0.1|255.255.0.0,1002|10.199.0.2|255.255.0.0"`).
pub fn parse_and_validate_gnb_node_route(
    raw: &str,
) -> Result<(String, Vec<GnbRouteEntry>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 16_384 {
        return Err("GNB 路由表为空或超出长度上限".to_owned());
    }
    if trimmed.starts_with('-') {
        return Err("GNB 路由参数不能以 '-' 开头".to_owned());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b',' | b'|' | b'/'))
    {
        return Err("GNB 路由表包含非法字符".to_owned());
    }

    let mut entries = Vec::new();
    let mut canonical = Vec::new();
    for item in trimmed.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let sep = if item.contains('|') { '|' } else { '/' };
        let mut parts = item.split(sep);
        let node_str = parts
            .next()
            .ok_or_else(|| format!("路由条目缺少节点号：{item}"))?;
        let ip_str = parts
            .next()
            .ok_or_else(|| format!("路由条目缺少虚拟 IP：{item}"))?;
        let mask_str = parts
            .next()
            .ok_or_else(|| format!("路由条目缺少掩码：{item}"))?;
        if parts.next().is_some() {
            return Err(format!("路由条目字段过多：{item}"));
        }
        let node_id = validate_gnb_node_id(
            node_str
                .parse::<u64>()
                .map_err(|_| format!("无效的路由节点号：{node_str}"))?,
        )?;
        let virtual_ip: Ipv4Addr = ip_str
            .parse()
            .map_err(|_| format!("无效的路由虚拟 IP：{ip_str}"))?;
        if virtual_ip.is_unspecified() {
            return Err(format!("路由虚拟 IP 不能为 0.0.0.0：{item}"));
        }
        let netmask: Ipv4Addr = mask_str
            .parse()
            .map_err(|_| format!("无效的路由子网掩码：{mask_str}"))?;
        entries.push(GnbRouteEntry {
            node_id,
            virtual_ip,
            netmask,
        });
        canonical.push(format!("{node_id}|{virtual_ip}|{netmask}"));
    }

    if entries.is_empty() {
        return Err("GNB 路由表未包含有效节点".to_owned());
    }
    if entries.len() > 256 {
        return Err("GNB Lite 路由节点数超过 256 上限".to_owned());
    }
    Ok((canonical.join(","), entries))
}

pub fn validate_gnb_node_route(raw: &str) -> Result<String, String> {
    parse_and_validate_gnb_node_route(raw).map(|(s, _)| s)
}

/// Checks `std::fs::symlink_metadata` without following links and rejects
/// symlinks or Windows NTFS reparse points (`FILE_ATTRIBUTE_REPARSE_POINT`).
pub fn ensure_path_not_reparse_point(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(md) => {
            if is_reparse_or_symlink(&md) {
                Err(format!(
                    "检测到符号链接或 NTFS 重解析点，已拒绝访问：{}",
                    path.display()
                ))
            } else {
                Ok(())
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("读取路径 {} 元数据失败：{e}", path.display())),
    }
}

fn is_reparse_or_symlink(md: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        md.file_type().is_symlink() || (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

/// Parsed summary of a custom GNB `conf/<NodeID>` directory (`node.conf` + `route.conf`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GnbParsedConf {
    pub local_node_id: u64,
    pub local_virtual_ip: Ipv4Addr,
    pub listen_port: Option<u16>,
    pub routes: Vec<GnbRouteEntry>,
}

/// Validates and parses a custom GNB `conf/<NodeID>` directory:
/// - Rejects option-injection leading `-` or control characters in path.
/// - Rejects symlinks / NTFS junctions on `conf_dir` and all descendants (up to 512 entries).
/// - Requires valid `node.conf` (`nodeid <u64>`) and `route.conf` containing a
///   host virtual IPv4 entry for `local_node_id`.
pub fn parse_gnb_conf_dir(conf_dir: &Path) -> Result<GnbParsedConf, String> {
    let raw_str = conf_dir.to_string_lossy();
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Err("自定义配置目录不能为空".to_owned());
    }
    if trimmed.starts_with('-') || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err("自定义配置目录路径包含非法前缀或控制字符".to_owned());
    }

    ensure_path_not_reparse_point(conf_dir)?;
    let root_md = std::fs::symlink_metadata(conf_dir)
        .map_err(|e| format!("无法访问配置目录 {}：{e}", conf_dir.display()))?;
    if !root_md.is_dir() {
        return Err(format!("配置路径不是有效目录：{}", conf_dir.display()));
    }

    // Walk `conf_dir` tree without following symlinks/junctions.
    let mut stack = vec![conf_dir.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("扫描配置目录 {} 失败：{e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("读取目录项失败：{e}"))?;
            let child = entry.path();
            ensure_path_not_reparse_point(&child)?;
            visited += 1;
            if visited > 512 {
                return Err(format!(
                    "配置目录 {} 文件数量超出安全上限",
                    conf_dir.display()
                ));
            }
            let child_md = std::fs::symlink_metadata(&child)
                .map_err(|e| format!("读取 {} 元数据失败：{e}", child.display()))?;
            if child_md.is_dir() {
                stack.push(child);
            }
        }
    }

    let node_conf_path = conf_dir.join("node.conf");
    ensure_path_not_reparse_point(&node_conf_path)?;
    let node_conf_raw = std::fs::read_to_string(&node_conf_path).map_err(|e| {
        format!(
            "缺少或无法读取 node.conf ({})：{e}",
            node_conf_path.display()
        )
    })?;

    let mut local_node_id: Option<u64> = None;
    let mut listen_port: Option<u16> = None;
    for line in node_conf_raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        // The config parser may override CLI switches. Keep discovery settings
        // under the same policy as the account and room launch paths.
        let option = lower
            .trim_start_matches(['\u{feff}', '-', ' '])
            .replace('_', "-");
        if ["node-detect", "multi-socket", "port-detect", "extreme"]
            .iter()
            .any(|key| option.starts_with(key))
            || option == "e"
        {
            return Err("node.conf 包含自定义 UDP 探测设置，请移除相关选项后重试。YQdesk 会自动限制探测范围。".to_owned());
        }
        for forbidden in ["ctl-block", "log-file-path", "pid-file", "node-cache-file"] {
            if lower.starts_with(forbidden) {
                return Err(format!(
                    "安全策略拒绝 node.conf 中覆写外部文件路径的指令 `{forbidden}`：{line}"
                ));
            }
        }
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(val) = parts.next() else {
            continue;
        };
        match key {
            "nodeid" => {
                let parsed = val
                    .parse::<u64>()
                    .map_err(|_| format!("node.conf 中 nodeid 无效：{val}"))?;
                local_node_id = Some(validate_gnb_node_id(parsed)?);
            }
            "listen" => {
                if let Ok(port) = val.parse::<u16>() {
                    if port > 0 {
                        listen_port = Some(port);
                    }
                } else if let Some((_, p)) = val.rsplit_once(':')
                    && let Ok(port) = p.parse::<u16>()
                    && port > 0
                {
                    listen_port = Some(port);
                }
            }
            _ => {}
        }
    }

    let local_node_id =
        local_node_id.ok_or_else(|| "node.conf 缺少有效的 `nodeid <编号>` 配置".to_owned())?;

    let route_conf_path = conf_dir.join("route.conf");
    ensure_path_not_reparse_point(&route_conf_path)?;
    let route_conf_raw = std::fs::read_to_string(&route_conf_path).map_err(|e| {
        format!(
            "缺少或无法读取 route.conf ({})：{e}",
            route_conf_path.display()
        )
    })?;

    let mut routes: Vec<GnbRouteEntry> = Vec::new();
    for line in route_conf_raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let sep = if line.contains('|') {
            '|'
        } else if line.contains('/') {
            '/'
        } else {
            continue;
        };
        let tokens: Vec<&str> = line.split(sep).map(str::trim).collect();
        // 2-column lines in route.conf are relay policies (`1002|auto` / `1002|1003`);
        // 3-column lines are IPv4 routes (`1001|10.1.0.1|255.255.0.0` or CIDR).
        if tokens.len() != 3 {
            continue;
        }
        let Ok(node_id) = tokens[0].parse::<u64>() else {
            continue;
        };
        if validate_gnb_node_id(node_id).is_err() {
            continue;
        }
        let Ok(ip) = tokens[1].parse::<Ipv4Addr>() else {
            continue;
        };
        let mask = if let Ok(m) = tokens[2].parse::<Ipv4Addr>() {
            m
        } else if let Ok(prefix) = tokens[2].parse::<u8>()
            && prefix <= 32
        {
            let bits = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            Ipv4Addr::from(bits)
        } else {
            continue;
        };
        // Only record host TUN IPs (where host part is non-zero or /32 non-zero last octet),
        // matching `load_route_config` in `gnb_conf_file.c`.
        let ip_u32 = u32::from(ip);
        let mask_u32 = u32::from(mask);
        let is_host_ip = if mask_u32 == u32::MAX {
            ip.octets()[3] != 0
        } else {
            mask_u32 != 0 && (ip_u32 & mask_u32) != ip_u32
        };
        if is_host_ip && !routes.iter().any(|r| r.node_id == node_id) {
            routes.push(GnbRouteEntry {
                node_id,
                virtual_ip: ip,
                netmask: mask,
            });
        }
    }

    if routes.is_empty() {
        return Err("route.conf 未包含任何有效的节点虚拟 IPv4 路由".to_owned());
    }
    let local_virtual_ip = routes
        .iter()
        .find(|r| r.node_id == local_node_id)
        .map(|r| r.virtual_ip)
        .ok_or_else(|| {
            format!("route.conf 中未找到本机节点 {local_node_id} 对应的虚拟 IPv4 地址")
        })?;

    Ok(GnbParsedConf {
        local_node_id,
        local_virtual_ip,
        listen_port,
        routes,
    })
}

/// Parsed status of a single node block from `gnb_ctl -b <map> -s --address-secure=off`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GnbCtlNodeStatus {
    pub node_id: u64,
    pub tun_ipv4: Option<Ipv4Addr>,
    pub in_bytes: u64,
    pub out_bytes: u64,
    pub is_local: bool,
    pub ipv4_direct: bool,
    pub ipv6_direct: bool,
    pub direct: bool,
    pub addr4_ping_latency_usec: u64,
    pub addr6_ping_latency_usec: u64,
    pub latency_ms: u32,
}

/// Parsed top-level output of `gnb_ctl -b <map> -s --address-secure=off`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GnbCtlStatus {
    pub wan4_port: u16,
    pub wan6_port: u16,
    pub local_node_id: Option<u64>,
    pub local_virtual_ip: Option<Ipv4Addr>,
    pub nodes: Vec<GnbCtlNodeStatus>,
}

impl GnbCtlStatus {
    /// The expected configuration is never a substitute for observations.
    pub fn matches_local(&self, node_id: u64, virtual_ip: &str) -> bool {
        node_id != 0
            && self.local_node_id == Some(node_id)
            && self.local_virtual_ip.is_some_and(|ip| {
                !ip.is_unspecified() && virtual_ip.trim().parse::<Ipv4Addr>() == Ok(ip)
            })
    }

    /// Iterates over all non-local peer nodes in the status dump.
    pub fn peers(&self) -> impl Iterator<Item = &GnbCtlNodeStatus> {
        let local_id = self.local_node_id;
        self.nodes
            .iter()
            .filter(move |n| !n.is_local && Some(n.node_id) != local_id)
    }

    /// Count of remote peers currently connected via IPv4 or IPv6 Direct Point-to-Point.
    pub fn direct_peer_count(&self) -> u32 {
        self.peers().filter(|n| n.direct).count() as u32
    }
}

fn parse_bracketed_u16(line: &str, prefix: &str) -> Option<u16> {
    let rest = line.strip_prefix(prefix)?.strip_prefix('[')?;
    let inside = rest.split(']').next()?;
    inside.trim().parse::<u16>().ok()
}

fn parse_key_u64(line: &str, key: &str) -> Option<u64> {
    let rest = line.strip_prefix(key)?;
    let rest = rest
        .strip_prefix(':')
        .or_else(|| rest.strip_prefix(' '))?
        .trim();
    let num_token = rest
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .filter(|s| !s.is_empty())?;
    num_token.parse::<u64>().ok()
}

fn finalize_ctl_node(mut node: GnbCtlNodeStatus) -> GnbCtlNodeStatus {
    node.direct = !node.is_local && (node.ipv4_direct || node.ipv6_direct);
    // GNB 1.7.0 clears the direct flag on timeout but retains the last RTT.
    let usec = if !node.direct {
        0
    } else if node.ipv4_direct && node.addr4_ping_latency_usec > 0 {
        node.addr4_ping_latency_usec
    } else if node.ipv6_direct {
        node.addr6_ping_latency_usec
    } else {
        0
    };
    node.latency_ms = (usec / 1_000).min(u64::from(u32::MAX)) as u32;
    node
}

/// Parses the exact text stdout produced by `gnb_ctl -b <map> -s --address-secure=off`
/// (matching `gnb_ctl_dump_status` in `ctl/gnb_ctl_dump.c`).
pub fn parse_gnb_ctl_status(raw: &str) -> Result<GnbCtlStatus, String> {
    let mut out = GnbCtlStatus::default();
    let mut current: Option<GnbCtlNodeStatus> = None;
    let mut saw_header_or_node = false;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("conf->conf_dir[") || line.starts_with("node_num[") {
            saw_header_or_node = true;
            continue;
        }
        if let Some(port) = parse_bracketed_u16(line, "wan4_port") {
            out.wan4_port = port;
            saw_header_or_node = true;
            continue;
        }
        if let Some(port) = parse_bracketed_u16(line, "wan6_port") {
            out.wan6_port = port;
            saw_header_or_node = true;
            continue;
        }
        if line.starts_with("====") {
            if let Some(prev) = current.take()
                && prev.node_id > 0
            {
                let finished = finalize_ctl_node(prev);
                if finished.is_local {
                    out.local_node_id = Some(finished.node_id);
                    out.local_virtual_ip = finished.tun_ipv4;
                }
                out.nodes.push(finished);
            }
            current = Some(GnbCtlNodeStatus::default());
            continue;
        }

        if let Some(rest) = line.strip_prefix("node ") {
            if let Ok(id) = rest.trim().parse::<u64>() {
                saw_header_or_node = true;
                if let Some(cur) = current.as_mut() {
                    if cur.node_id > 0 {
                        let prev = std::mem::take(cur);
                        let finished = finalize_ctl_node(prev);
                        if finished.is_local {
                            out.local_node_id = Some(finished.node_id);
                            out.local_virtual_ip = finished.tun_ipv4;
                        }
                        out.nodes.push(finished);
                    }
                    cur.node_id = id;
                } else {
                    current = Some(GnbCtlNodeStatus {
                        node_id: id,
                        ..GnbCtlNodeStatus::default()
                    });
                }
            }
            continue;
        }

        let Some(cur) = current.as_mut() else {
            continue;
        };

        if let Some(usec) = parse_key_u64(line, "addr4_ping_latency_usec") {
            cur.addr4_ping_latency_usec = usec;
        } else if let Some(usec) = parse_key_u64(line, "addr6_ping_latency_usec") {
            cur.addr6_ping_latency_usec = usec;
        } else if let Some(ip_str) = line.strip_prefix("tun_ipv4 ") {
            if let Ok(ip) = ip_str.trim().parse::<Ipv4Addr>()
                && !ip.is_unspecified()
            {
                cur.tun_ipv4 = Some(ip);
            }
        } else if line.starts_with("in ") {
            // Matches `printf("in  %"PRIu64" (%s)\n", ...)` (note double space after `in`).
            let mut parts = line.split_whitespace();
            if parts.next() == Some("in")
                && let Some(num_str) = parts.next()
                && let Ok(bytes) = num_str.parse::<u64>()
            {
                cur.in_bytes = bytes;
            }
        } else if line.starts_with("out ") {
            let mut parts = line.split_whitespace();
            if parts.next() == Some("out")
                && let Some(num_str) = parts.next()
                && let Ok(bytes) = num_str.parse::<u64>()
            {
                cur.out_bytes = bytes;
            }
        } else if line == "ipv4 Local node" || line == "ipv6 Local node" {
            cur.is_local = true;
        } else if line == "ipv4 Direct Point to Point" {
            cur.ipv4_direct = true;
        } else if line == "ipv6 Direct Point to Point" {
            cur.ipv6_direct = true;
        }
    }

    if let Some(last) = current.take()
        && last.node_id > 0
    {
        let finished = finalize_ctl_node(last);
        if finished.is_local {
            out.local_node_id = Some(finished.node_id);
            out.local_virtual_ip = finished.tun_ipv4;
        }
        out.nodes.push(finished);
    }

    if !saw_header_or_node && out.nodes.is_empty() {
        return Err("未能解析 gnb_ctl 状态输出（共享内存控制块可能尚未就绪）".to_owned());
    }
    Ok(out)
}

/// A previous process can leave a readable control block behind. Never
/// accept that block as evidence that a replacement process initialized.
pub fn clear_gnb_ctl_map(path: &Path) -> Result<(), String> {
    ensure_path_not_reparse_point(path)?;
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("无法清理旧的 GNB 控制块：{e}")),
    }
}

#[cfg(any(windows, test))]
fn is_gnb_wintun(name: &str, adapter: &str, ip: Ipv4Addr) -> bool {
    // The bundled OpenGNB Wintun backend creates P2PNet and requests a GUID
    // derived from the local IPv4. The latter also covers renamed adapters.
    let [a, b, c, d] = ip.octets();
    let expected = format!("deadbabe-cafe-beef-0123-4567{a:02x}{b:02x}{c:02x}{d:02x}");
    name.eq_ignore_ascii_case("P2PNet")
        || adapter
            .trim_matches(['{', '}'])
            .eq_ignore_ascii_case(&expected)
}

#[cfg(any(target_os = "macos", test))]
fn is_gnb_utun(name: &str, expected: Option<&str>) -> bool {
    expected.is_none_or(|s| s == name)
        && name
            .strip_prefix("utun")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[test]
fn only_numeric_utun_names_are_valid() {
    assert!(is_gnb_utun("utun12", None));
    assert!(is_gnb_utun("utun12", Some("utun12")));
    assert!(!is_gnb_utun("utun12", Some("utun1")));
    for name in ["en0", "utun", "utun-1", "utun0abc"] {
        assert!(!is_gnb_utun(name, Some(name)));
    }
}

/// A failed enumeration must not be mistaken for a missing, previously authorized adapter.
pub fn gnb_interface_up(ip: Ipv4Addr, mac_utun: Option<&str>) -> std::io::Result<bool> {
    #[cfg(not(target_os = "macos"))]
    let _ = mac_utun;
    Ok(if_addrs::get_if_addrs()?.iter().any(|iface| {
        let up = iface.is_oper_up() && iface.ip() == IpAddr::V4(ip);
        #[cfg(windows)]
        let up = up && is_gnb_wintun(&iface.name, &iface.adapter_name, ip);
        #[cfg(target_os = "macos")]
        let up = up && is_gnb_utun(&iface.name, mac_utun);
        up
    }))
}

const GNB_CTL_MAX_STDOUT_BYTES: usize = 256 * 1024;

fn checked_ctl_output(
    success: bool,
    bytes: &[u8],
    interface_up: impl FnOnce(Ipv4Addr) -> bool,
) -> Result<GnbCtlStatus, String> {
    if !success || bytes.len() > GNB_CTL_MAX_STDOUT_BYTES {
        return Err("gnb_ctl 执行失败或输出不完整".to_owned());
    }
    let status = parse_gnb_ctl_status(&String::from_utf8_lossy(bytes))?;
    let Some(ip) = status.local_virtual_ip else {
        return Err("等待 GNB 本机节点和虚拟地址".to_owned());
    };
    if status.nodes.iter().filter(|n| n.is_local).count() != 1 || !interface_up(ip) {
        return Err("等待 GNB 虚拟网卡启用并分配地址".to_owned());
    }
    Ok(status)
}

/// Both the service and the local runner use the same bounded sample.
/// Never include raw ctl output in an error: it can contain key material.
pub fn sample_gnb_ctl(
    ctl_exe: &Path,
    ctl_map: &Path,
    timeout: std::time::Duration,
) -> Result<GnbCtlStatus, String> {
    sample_gnb_ctl_on_interface(ctl_exe, ctl_map, timeout, None)
}

pub fn sample_gnb_ctl_on_interface(
    ctl_exe: &Path,
    ctl_map: &Path,
    timeout: std::time::Duration,
    mac_utun: Option<&str>,
) -> Result<GnbCtlStatus, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if !check_regular_non_reparse_file(ctl_exe) || !check_regular_non_reparse_file(ctl_map) {
        return Err("等待 GNB 控制块就绪".to_owned());
    }
    let mut cmd = Command::new(ctl_exe);
    cmd.arg("-b")
        .arg(ctl_map)
        .arg("-s")
        .arg("--address-secure=off")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("启动 gnb_ctl 失败：{e}"))?;
    let pipe = child
        .stdout
        .take()
        .ok_or_else(|| "无法读取 gnb_ctl 输出".to_owned())?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.take(GNB_CTL_MAX_STDOUT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let deadline = Instant::now() + timeout;
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(e) => format!("检查 gnb_ctl 状态失败：{e}"),
                    _ => format!("gnb_ctl 超时（>{}ms）", timeout.as_millis()),
                });
            }
        }
    };
    let bytes = reader
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| "读取 gnb_ctl 输出失败".to_owned())?;
    checked_ctl_output(success, &bytes, |ip| {
        gnb_interface_up(ip, mac_utun).unwrap_or(false)
    })
}

/// Only run the Windows engine/driver combination validated for our UDP policy.
/// Reuse the packaging lock. Do not hash on every poll of an existing process.
pub fn verify_windows_gnb_runtime(exe: &Path) -> Result<(), String> {
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../../../packaging/windows/gnb-win64.json"))
            .map_err(|_| "无法读取内置 GNB 组件清单".to_owned())?;
    for name in ["gnb.exe", "gnb_ctl.exe", "wintun.dll"] {
        let path = exe.with_file_name(name);
        let valid = manifest["files"][name].as_str().is_some_and(|expected| {
            let Ok(mut file) = std::fs::File::open(path) else {
                return false;
            };
            let mut hash = Sha256::new();
            let mut buffer = [0u8; 16384];
            loop {
                match std::io::Read::read(&mut file, &mut buffer) {
                    Ok(0) => break,
                    Ok(n) => hash.update(&buffer[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return false,
                }
            }
            expected.eq_ignore_ascii_case(&hex_lower(&hash.finalize()))
        });
        if !valid {
            return Err(format!(
                "GNB 组件 {name} 缺失或版本不匹配，已阻止启动。请用同一安装包修复，仍可使用局域网直连"
            ));
        }
    }
    Ok(())
}

#[test]
fn mismatched_engine_is_rejected_before_launch() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("gnb.exe");
    std::fs::write(&exe, b"stale").unwrap();
    let error = verify_windows_gnb_runtime(&exe).unwrap_err();
    assert!(error.contains("gnb.exe") && error.contains("局域网直连"));
    assert!(!error.contains(&dir.path().display().to_string()));
}

/// Discovered `gnb.exe`, `gnb_ctl.exe`, and `wintun.dll` paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GnbBinaryProbe {
    pub gnb_exe: Option<PathBuf>,
    pub gnb_ctl_exe: Option<PathBuf>,
    pub wintun_dll: Option<PathBuf>,
    pub binary_found: bool,
    pub wintun_found: bool,
}

fn check_regular_non_reparse_file(path: &Path) -> bool {
    ensure_path_not_reparse_point(path).is_ok()
        && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// Probes `dir` for `gnb.exe`, `gnb_ctl.exe`, and `wintun.dll`, rejecting
/// symlinks and NTFS reparse points at both directory and file levels.
pub fn probe_gnb_in_dir(dir: &Path) -> Option<GnbBinaryProbe> {
    if ensure_path_not_reparse_point(dir).is_err() {
        return None;
    }
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let (gnb_name, ctl_name) = if cfg!(windows) {
        ("gnb.exe", "gnb_ctl.exe")
    } else {
        ("gnb", "gnb_ctl")
    };
    let gnb = dir.join(gnb_name);
    let ctl = dir.join(ctl_name);
    let wintun = dir.join("wintun.dll");
    let has_gnb = check_regular_non_reparse_file(&gnb);
    let has_ctl = check_regular_non_reparse_file(&ctl);
    let has_wintun = if cfg!(windows) {
        check_regular_non_reparse_file(&wintun)
    } else {
        true
    };
    if !has_gnb && !has_ctl && !(cfg!(windows) && has_wintun) {
        return None;
    }
    Some(GnbBinaryProbe {
        gnb_exe: has_gnb.then_some(gnb),
        gnb_ctl_exe: has_ctl.then_some(ctl),
        wintun_dll: (cfg!(windows) && has_wintun).then_some(wintun),
        binary_found: has_gnb && has_ctl,
        wintun_found: has_wintun,
    })
}

/// Validates every GNB launch parameter against strict whitelists (rejecting
/// `-` option injection, control characters, and reparse points) and returns
/// the `Command::args` vector for `gnb.exe`.
#[allow(clippy::too_many_arguments)]
pub fn build_validated_gnb_args(
    mode_raw: &str,
    node_id: u64,
    index_addr: &str,
    node_route: &str,
    passcode: &str,
    listen_port: u16,
    custom_conf_dir: &str,
    ctl_block_path: &Path,
) -> Result<Vec<String>, String> {
    ensure_path_not_reparse_point(ctl_block_path)?;
    // Use only advertised endpoints. GNB restores its adjacent-port
    // defaults unless all three fields of port-detect are present.
    const DISCOVERY_FLAGS: [&str; 3] = [
        "--node-detect-worker=off",
        "--multi-socket=off",
        "--port-detect=0,1024,65535",
    ];
    let map_str = ctl_block_path.to_string_lossy().trim().to_owned();
    if map_str.is_empty()
        || map_str.starts_with('-')
        || map_str.bytes().any(|b| b.is_ascii_control())
    {
        return Err("无效的 GNB 控制块路径".to_owned());
    }
    let mode = GnbMode::parse(mode_raw).ok_or_else(|| format!("无效的 GNB 模式：{mode_raw}"))?;
    let mut args = match mode {
        GnbMode::Account | GnbMode::Room => {
            let valid_id = validate_gnb_node_id(node_id)?;
            let valid_index = normalize_and_validate_gnb_index_addr(index_addr)?;
            let resolved_index = resolve_gnb_index_addr_for_cli(&valid_index);
            let valid_route = validate_gnb_node_route(node_route)?;
            let valid_pass = validate_gnb_passcode_hex(passcode)?;
            let port = if listen_port == 0 {
                DEFAULT_GNB_LISTEN_PORT
            } else {
                listen_port
            };
            vec![
                "-n".to_owned(),
                valid_id.to_string(),
                "-I".to_owned(),
                resolved_index,
                "-r".to_owned(),
                valid_route,
                "-p".to_owned(),
                valid_pass,
                "-l".to_owned(),
                port.to_string(),
            ]
        }
        GnbMode::CustomConf => {
            let conf_path = Path::new(custom_conf_dir.trim());
            let _ = parse_gnb_conf_dir(conf_path)?;
            let conf_str = conf_path.to_string_lossy().trim().to_owned();
            vec!["-c".to_owned(), conf_str]
        }
    };
    args.extend(["-b".to_owned(), map_str]);
    args.extend(DISCOVERY_FLAGS.map(str::to_owned));
    args.push("-q".to_owned());
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_starts_never_enable_port_sweeps_or_multiple_sockets() {
        for mode in ["account", "room"] {
            for port in [0, 9901] {
                let args = build_validated_gnb_args(
                    mode,
                    1001,
                    "192.0.2.1/9001",
                    "1001|10.199.0.1|255.255.0.0,1002|10.199.0.2|255.255.0.0",
                    "11223344",
                    port,
                    "",
                    Path::new("managed-test.map"),
                )
                .unwrap();
                assert!(!args.iter().any(|arg| arg == "-E"));
                for (flag, value) in [
                    ("--node-detect-worker", "off"),
                    ("--multi-socket", "off"),
                    ("--port-detect", "0,1024,65535"),
                ] {
                    let settings = args
                        .iter()
                        .filter(|s| s.starts_with(flag))
                        .collect::<Vec<_>>();
                    assert_eq!(settings, [&format!("{flag}={value}")]);
                }
                let expected = if port == 0 {
                    DEFAULT_GNB_LISTEN_PORT
                } else {
                    port
                };
                assert!(
                    args.windows(2)
                        .any(|pair| pair[0] == "-l" && pair[1] == expected.to_string())
                );
            }
        }
    }

    /// Exact output format emitted by `ctl/gnb_ctl_dump.c` (`gnb_ctl_dump_status`).
    const SAMPLE_GNB_CTL_DUMP: &str = r#"conf->conf_dir[]
node_num[3]
wan6_port[9002]
wan4_port[9002]

====================
node 1001
addr4_ping_latency_usec 0
tun_ipv6 64:ff9b::10.199.0.1
tun_ipv4 10.199.0.1
in  0 (0 bytes)
out 0 (0 bytes)
public_key 0000000000000000000000000000000000000000000000000000000000000000
shared_secret_sha512 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
crypto_key bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
key512 cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc
ipv6 Local node
ipv4 Local node
ping_ts_sec:0(1970-01-01 08:00:00)
addr6_ping_latency_usec:0
addr4_ping_latency_usec:0
detect_count 0
wan_ipv6 ::.0
wan_ipv4 0.0.0.0:0
available_address6:
available_address4:
static_address_list num[0]:
dynamic_address_list num[0]:
resolv_address_list num[0]:
push_address_list num[0]:
unified node:  0,0,0,0,
unified_forwarding_recv_seq_array:  0,0,0,0,

====================
node 1002
addr4_ping_latency_usec 8420
tun_ipv6 64:ff9b::10.199.0.2
tun_ipv4 10.199.0.2
in  1572864 (1.500M bytes)
out 524288 (512.000K bytes)
public_key 1111111111111111111111111111111111111111111111111111111111111111
shared_secret_sha512 dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd
crypto_key eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee
key512 ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff
ipv6 InDirect
ipv4 Direct Point to Point
ping_ts_sec:1735212000(2026-12-26 17:20:00)
addr6_ping_latency_usec:0
addr4_ping_latency_usec:8420
detect_count 12
wan_ipv6 ::.0
wan_ipv4 203.0.113.45:54120
available_address6:
available_address4:
address 203.0.113.45:54120 ts_sec[1735212000](2026-12-26 17:20:00) latency_usec[8420]
static_address_list num[0]:
dynamic_address_list num[1]:
address idx=0 203.0.113.45:54120 ts_sec[1735212000](2026-12-26 17:20:00) latency_usec[8420]
resolv_address_list num[0]:
push_address_list num[0]:
unified node:  0,0,0,0,
unified_forwarding_recv_seq_array:  0,0,0,0,

====================
node 1003
addr4_ping_latency_usec 0
tun_ipv6 64:ff9b::10.199.0.3
tun_ipv4 10.199.0.3
in  1024 (1024 bytes)
out 2048 (2.000K bytes)
ipv6 InDirect
ipv4 InDirect
ping_ts_sec:1735211900(2026-12-26 17:18:20)
addr6_ping_latency_usec:0
addr4_ping_latency_usec:0
detect_count 35
"#;

    #[test]
    fn ready_sample_requires_success_local_identity_and_an_operational_adapter() {
        let dump = SAMPLE_GNB_CTL_DUMP.as_bytes();
        let local = Ipv4Addr::new(10, 199, 0, 1);
        let good = checked_ctl_output(true, dump, |ip| ip == local).unwrap();
        assert!(good.matches_local(1001, "10.199.0.1"));
        assert!(!good.matches_local(1002, "10.199.0.1"));
        assert!(!good.matches_local(1001, "10.199.0.2"));
        assert!(checked_ctl_output(false, dump, |_| true).is_err());
        assert!(checked_ctl_output(true, dump, |_| false).is_err());
        for partial in [
            // gnb_ctl 1.7.0 exits successfully even when the map is unavailable.
            "open ctl block error [fixture.map]\n",
            "wan4_port[9002]",
            "node 1001\nipv4 Local node",
            "node 1001\ntun_ipv4 10.199.0.1\nipv4 Direct Point to Point",
            "node 1\nipv4 Local node\nnode 2\ntun_ipv4 10.199.0.1\nipv4 Local node",
        ] {
            assert!(checked_ctl_output(true, partial.as_bytes(), |_| true).is_err());
        }
        assert!(is_gnb_wintun("P2PNet", "", local));
        assert!(is_gnb_wintun(
            "Renamed",
            "{DEADBABE-CAFE-BEEF-0123-45670AC70001}",
            local
        ));
        assert!(!is_gnb_wintun("Ethernet", "", local));
        let mut oversized = dump.to_vec();
        oversized.resize(GNB_CTL_MAX_STDOUT_BYTES + 1, b' ');
        assert!(checked_ctl_output(true, &oversized, |_| true).is_err());
    }

    #[test]
    fn restart_refuses_an_unremovable_old_control_block() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gnb.map");
        clear_gnb_ctl_map(&path).unwrap();
        std::fs::write(&path, b"stale").unwrap();
        clear_gnb_ctl_map(&path).unwrap();
        assert!(!path.exists());
        std::fs::create_dir(&path).unwrap();
        assert!(clear_gnb_ctl_map(&path).is_err());
        assert!(path.is_dir());
    }

    #[test]
    fn ctl_latency_ignores_stale_samples_from_inactive_address_families() {
        for (v4, v6, us4, expected_ms) in [
            ("InDirect", "Direct Point to Point", 8_400, 14),
            ("InDirect", "InDirect", 8_400, 0),
            ("Direct Point to Point", "InDirect", 0, 0),
            ("Direct Point to Point", "Direct Point to Point", 8_400, 8),
            ("Direct Point to Point", "Direct Point to Point", 0, 14),
            ("Local node", "Local node", 8_400, 0),
        ] {
            let dump = format!(
                "node 1002\ntun_ipv4 10.199.0.2\nipv6 {v6}\nipv4 {v4}\n\
                 addr6_ping_latency_usec:14900\naddr4_ping_latency_usec:{us4}\n"
            );
            let status = parse_gnb_ctl_status(&dump).unwrap();
            assert_eq!(status.nodes[0].latency_ms, expected_ms, "{dump}");
        }
    }

    #[test]
    fn parse_gnb_ctl_status_extracts_local_and_peer_metrics_from_real_dump() {
        let status = parse_gnb_ctl_status(SAMPLE_GNB_CTL_DUMP).expect("valid dump");
        assert_eq!(status.wan4_port, 9002);
        assert_eq!(status.wan6_port, 9002);
        assert_eq!(status.local_node_id, Some(1001));
        assert_eq!(status.local_virtual_ip, Some(Ipv4Addr::new(10, 199, 0, 1)));
        assert_eq!(status.direct_peer_count(), 1);
        assert_eq!(status.nodes.len(), 3);

        let peers: Vec<&GnbCtlNodeStatus> = status.peers().collect();
        assert_eq!(peers.len(), 2);

        let p2 = peers[0];
        assert_eq!(p2.node_id, 1002);
        assert_eq!(p2.tun_ipv4, Some(Ipv4Addr::new(10, 199, 0, 2)));
        assert_eq!(p2.in_bytes, 1_572_864);
        assert_eq!(p2.out_bytes, 524_288);
        assert!(p2.ipv4_direct);
        assert!(!p2.ipv6_direct);
        assert!(p2.direct);
        assert_eq!(p2.addr4_ping_latency_usec, 8_420);
        assert_eq!(p2.latency_ms, 8);

        let p3 = peers[1];
        assert_eq!(p3.node_id, 1003);
        assert_eq!(p3.tun_ipv4, Some(Ipv4Addr::new(10, 199, 0, 3)));
        assert_eq!(p3.in_bytes, 1_024);
        assert_eq!(p3.out_bytes, 2_048);
        assert!(!p3.direct);
        assert_eq!(p3.latency_ms, 0);

        // IPv6 direct fallback latency test
        let v6_dump = "wan4_port[9005]\n====================\nnode 1002\ntun_ipv4 10.199.0.2\nipv6 Direct Point to Point\nipv4 InDirect\naddr6_ping_latency_usec:14900\naddr4_ping_latency_usec:0\n";
        let v6_status = parse_gnb_ctl_status(v6_dump).expect("v6 dump");
        let v6_peer = v6_status.peers().next().unwrap();
        assert!(v6_peer.direct);
        assert_eq!(v6_peer.latency_ms, 14);

        assert!(parse_gnb_ctl_status("error: open map failed").is_err());
    }

    #[test]
    fn room_proof_and_cli_validators_enforce_privacy_and_block_injection() {
        let proof_a = compute_gnb_room_proof("studio-42", "mySecret!");
        let proof_b = compute_gnb_room_proof("studio-42", "otherSecret!");
        let proof_c = compute_gnb_room_proof("studio-43", "mySecret!");
        assert_eq!(proof_a.len(), 64);
        assert!(
            proof_a
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_ne!(proof_a, proof_b);
        assert_ne!(proof_a, proof_c);
        assert!(!proof_a.contains("mySecret"));

        // Exact SHA-256 vector check for "yq-gnb-room:room1:pass1"
        let expected = hex_lower(&Sha256::digest(b"yq-gnb-room:room1:pass1"));
        assert_eq!(compute_gnb_room_proof("room1", "pass1"), expected);

        assert_eq!(derive_gnb_wire_passcode_hex(""), "fffcfffe");
        assert_eq!(derive_gnb_wire_passcode_hex("0xA1B2C3D4"), "a1b2c3d4");
        let derived = derive_gnb_wire_passcode_hex("--evil-flag");
        assert_eq!(derived.len(), 8);
        assert!(validate_gnb_passcode_hex(&derived).is_ok());
        assert!(validate_gnb_passcode_hex("-p").is_err());
        assert!(validate_gnb_passcode_hex("123456789").is_err());
        assert!(validate_gnb_passcode_hex("zzzzzzzz").is_err());

        assert_eq!(
            normalize_and_validate_gnb_index_addr("").unwrap(),
            DEFAULT_GNB_INDEX_ADDR
        );
        assert_eq!(
            normalize_and_validate_gnb_index_addr("107.172.127.175:9001").unwrap(),
            "107.172.127.175/9001"
        );
        assert!(normalize_and_validate_gnb_index_addr("-e cmd.exe").is_err());
        assert!(normalize_and_validate_gnb_index_addr("107.172.127.175/0").is_err());
        assert!(normalize_and_validate_gnb_index_addr("107.172.127.175/9001;whoami").is_err());

        assert_eq!(
            validate_gnb_node_route("1001|10.199.0.1|255.255.0.0,1002/10.199.0.2/255.255.0.0")
                .unwrap(),
            "1001|10.199.0.1|255.255.0.0,1002|10.199.0.2|255.255.0.0"
        );
        assert!(validate_gnb_node_route("-r 1001|10.199.0.1|255.255.0.0").is_err());
        assert!(validate_gnb_node_route("1001|10.199.0.1|255.255.0.0 --es-argv=bad").is_err());

        assert!(validate_gnb_room_id("-bad").is_err());
        assert!(validate_gnb_room_id("room with space").is_err());
        assert_eq!(
            validate_gnb_room_id("team_alpha-01").unwrap(),
            "team_alpha-01"
        );
    }

    #[test]
    fn parse_gnb_conf_dir_validates_files_and_rejects_reparse_points() {
        let tmp = tempfile::tempdir().unwrap();
        let conf_dir = tmp.path().join("1001");
        std::fs::create_dir_all(&conf_dir).unwrap();
        std::fs::write(
            conf_dir.join("node.conf"),
            "# sample node.conf\nnodeid 1001\nlisten 9003\n",
        )
        .unwrap();
        std::fs::write(
            conf_dir.join("route.conf"),
            "1001|10.1.0.1|255.255.0.0\n1002/10.1.0.2/255.255.0.0\n1002|auto\n",
        )
        .unwrap();

        let parsed = parse_gnb_conf_dir(&conf_dir).expect("valid conf_dir");
        assert_eq!(parsed.local_node_id, 1001);
        assert_eq!(parsed.local_virtual_ip, Ipv4Addr::new(10, 1, 0, 1));
        assert_eq!(parsed.listen_port, Some(9003));
        assert_eq!(parsed.routes.len(), 2);

        // Custom configs cannot reactivate native port prediction.
        let dir = conf_dir.to_str().unwrap();
        let args = build_validated_gnb_args(
            "custom_conf",
            0,
            "",
            "",
            "",
            0,
            dir,
            Path::new("custom-test.map"),
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "-c",
                dir,
                "-b",
                "custom-test.map",
                "--node-detect-worker=off",
                "--multi-socket=off",
                "--port-detect=0,1024,65535",
                "-q"
            ]
        );
        for override_line in [
            "node-detect-worker on",
            "MULTI_SOCKET on",
            "port-detect 25,1024,65535",
            "--port-detect=9",
            "-E",
            "extreme-nat-traversal on",
        ] {
            std::fs::write(
                conf_dir.join("node.conf"),
                format!("nodeid 1001\n{override_line}\n"),
            )
            .unwrap();
            assert!(parse_gnb_conf_dir(&conf_dir).unwrap_err().contains("UDP"));
        }

        // Missing local node in route.conf must fail.
        let bad_dir = tmp.path().join("1099");
        std::fs::create_dir_all(&bad_dir).unwrap();
        std::fs::write(bad_dir.join("node.conf"), "nodeid 1099\n").unwrap();
        std::fs::write(bad_dir.join("route.conf"), "1001|10.1.0.1|255.255.0.0\n").unwrap();
        assert!(parse_gnb_conf_dir(&bad_dir).is_err());

        // Forbidden path-override directives in node.conf (`ctl-block`, `log-file-path`,
        // `pid-file`, `node-cache-file`) must be rejected (case-insensitive prefix match).
        for directive in [
            r"ctl-block C:\Windows\Temp\evil.map",
            r"CTL-BLOCK_EXTRA C:\evil.map",
            r"log-file-path C:\Windows\System32",
            r"PID-FILE C:\Windows\evil.pid",
            r"node-cache-file C:\Windows\evil.dump",
        ] {
            let inj_dir = tmp.path().join("inj_conf");
            std::fs::create_dir_all(&inj_dir).unwrap();
            std::fs::write(
                inj_dir.join("node.conf"),
                format!("nodeid 1001\n{directive}\n"),
            )
            .unwrap();
            std::fs::write(inj_dir.join("route.conf"), "1001|10.1.0.1|255.255.0.0\n").unwrap();
            let err = parse_gnb_conf_dir(&inj_dir)
                .expect_err("path-override directive in node.conf must be rejected");
            assert!(err.contains("安全策略拒绝"), "unexpected err: {err}");
            let _ = std::fs::remove_dir_all(&inj_dir);
        }

        // NTFS junction / symlink reparse-point test on Windows.
        #[cfg(windows)]
        {
            let junction_path = tmp.path().join("junction_conf");
            let status = std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &junction_path.to_string_lossy(),
                    &conf_dir.to_string_lossy(),
                ])
                .output();
            if let Ok(out) = status
                && out.status.success()
            {
                let err = parse_gnb_conf_dir(&junction_path)
                    .expect_err("NTFS junction conf_dir must be rejected");
                assert!(err.contains("重解析点") || err.contains("符号链接"));

                // Also test a junction nested inside a legitimate conf_dir.
                let nested_dir = tmp.path().join("nested_conf");
                std::fs::create_dir_all(&nested_dir).unwrap();
                std::fs::write(nested_dir.join("node.conf"), "nodeid 1001\n").unwrap();
                std::fs::write(nested_dir.join("route.conf"), "1001|10.1.0.1|255.255.0.0\n")
                    .unwrap();
                let sub_junction = nested_dir.join("security");
                let sub_out = std::process::Command::new("cmd")
                    .args([
                        "/C",
                        "mklink",
                        "/J",
                        &sub_junction.to_string_lossy(),
                        &conf_dir.to_string_lossy(),
                    ])
                    .output();
                if let Ok(so) = sub_out
                    && so.status.success()
                {
                    assert!(
                        parse_gnb_conf_dir(&nested_dir).is_err(),
                        "nested NTFS junction inside conf_dir must be rejected"
                    );
                    let _ = std::fs::remove_dir(&sub_junction);
                }
                let _ = std::fs::remove_dir(&junction_path);
            }
        }
    }
}
