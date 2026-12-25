//! Pure-stdlib Wake-on-LAN (WOL) magic packet builder and UDP broadcaster.
//!
//! Magic packet layout (102 bytes):
//! - 6 bytes of `0xFF`
//! - 16 repetitions of the target 6-byte MAC address

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};

/// Standard Wake-on-LAN magic packet length: `6 + 16 * 6 = 102` bytes.
pub const MAGIC_PACKET_LEN: usize = 102;

/// Primary and secondary conventional WOL UDP destination ports.
pub const WOL_PORTS: [u16; 2] = [9, 7];

/// Parses a MAC address in any of the four standard notations:
/// - `AA:BB:CC:DD:EE:FF`
/// - `AA-BB-CC-DD-EE-FF`
/// - `AABB.CCDD.EEFF`
/// - `AABBCCDDEEFF`
///
/// Leading/trailing whitespace is ignored and hex digits are case-insensitive.
pub fn parse_mac(raw: &str) -> Result<[u8; 6], String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("MAC 地址不能为空".to_owned());
    }

    let mut hex = String::with_capacity(12);
    if trimmed.contains(':') {
        let parts: Vec<&str> = trimmed.split(':').collect();
        if parts.len() != 6 || parts.iter().any(|p| p.len() != 2) {
            return Err(format!("无效的 MAC 地址格式：{trimmed}"));
        }
        for p in parts {
            hex.push_str(p);
        }
    } else if trimmed.contains('-') {
        let parts: Vec<&str> = trimmed.split('-').collect();
        if parts.len() != 6 || parts.iter().any(|p| p.len() != 2) {
            return Err(format!("无效的 MAC 地址格式：{trimmed}"));
        }
        for p in parts {
            hex.push_str(p);
        }
    } else if trimmed.contains('.') {
        let parts: Vec<&str> = trimmed.split('.').collect();
        if parts.len() != 3 || parts.iter().any(|p| p.len() != 4) {
            return Err(format!("无效的 MAC 地址格式：{trimmed}"));
        }
        for p in parts {
            hex.push_str(p);
        }
    } else {
        if trimmed.len() != 12 {
            return Err(format!("无效的 MAC 地址格式：{trimmed}"));
        }
        hex.push_str(trimmed);
    }

    if hex.len() != 12 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("无效的 MAC 地址格式：{trimmed}"));
    }

    let mut out = [0u8; 6];
    for (idx, slot) in out.iter_mut().enumerate() {
        let pair = &hex[idx * 2..idx * 2 + 2];
        *slot =
            u8::from_str_radix(pair, 16).map_err(|_| format!("无效的 MAC 地址格式：{trimmed}"))?;
    }
    Ok(out)
}

/// Formats a 6-byte MAC address in canonical uppercase colon notation
/// (`AA:BB:CC:DD:EE:FF`).
pub fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

/// Builds a standard 102-byte Wake-on-LAN magic packet for `mac`.
pub fn build_magic_packet(mac: [u8; 6]) -> [u8; MAGIC_PACKET_LEN] {
    let mut packet = [0xFFu8; MAGIC_PACKET_LEN];
    for i in 0..16 {
        let start = 6 + i * 6;
        packet[start..start + 6].copy_from_slice(&mac);
    }
    packet
}

/// Validates and resolves an optional custom broadcast destination into one or
/// more IPv4 UDP target addresses.
///
/// Accepts either an IPv4 address (`192.168.1.255`, targeting ports 9 and 7)
/// or an explicit IPv4 socket address (`192.168.1.255:9`).
pub fn parse_broadcast_targets(custom_broadcast: Option<&str>) -> Result<Vec<SocketAddr>, String> {
    let mut targets = Vec::with_capacity(4);
    for port in WOL_PORTS {
        targets.push(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port)));
    }
    if let Some(raw) = custom_broadcast.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(ip) = raw.parse::<Ipv4Addr>() {
            for port in WOL_PORTS {
                let addr = SocketAddr::V4(SocketAddrV4::new(ip, port));
                if !targets.contains(&addr) {
                    targets.push(addr);
                }
            }
        } else if let Ok(v4) = raw.parse::<SocketAddrV4>() {
            let addr = SocketAddr::V4(v4);
            if !targets.contains(&addr) {
                targets.push(addr);
            }
        } else {
            return Err(format!("无效的广播地址：{raw}"));
        }
    }
    Ok(targets)
}

/// Sends a Wake-on-LAN magic packet to every target address over UDP with
/// `SO_BROADCAST` enabled, returning the list of addresses that succeeded.
pub fn send_magic_packet_to(
    mac: [u8; 6],
    targets: &[SocketAddr],
) -> Result<Vec<SocketAddr>, String> {
    if targets.is_empty() {
        return Err("没有有效的 WOL 目标地址".to_owned());
    }
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|e| format!("创建 WOL UDP 套接字失败：{e}"))?;
    socket
        .set_broadcast(true)
        .map_err(|e| format!("开启 UDP 广播权限失败：{e}"))?;

    let packet = build_magic_packet(mac);
    let mut sent = Vec::with_capacity(targets.len());
    let mut last_err: Option<std::io::Error> = None;

    for &target in targets {
        match socket.send_to(&packet, target) {
            Ok(n) if n == MAGIC_PACKET_LEN => sent.push(target),
            Ok(n) => {
                last_err = Some(std::io::Error::other(format!(
                    "魔术包发送不完整（{n}/{MAGIC_PACKET_LEN} 字节）"
                )));
            }
            Err(err) => last_err = Some(err),
        }
    }

    if sent.is_empty() {
        let reason = last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "未知网络错误".to_owned());
        Err(format!("发送 WOL 魔术包失败：{reason}"))
    } else {
        Ok(sent)
    }
}

/// Sends a Wake-on-LAN magic packet to `255.255.255.255:9` and `:7`, plus an
/// optional custom IPv4 broadcast address on ports `:9` and `:7` (or an
/// explicit `ip:port`).
pub fn send_magic_packet(
    mac: [u8; 6],
    custom_broadcast: Option<&str>,
) -> Result<Vec<SocketAddr>, String> {
    let targets = parse_broadcast_targets(custom_broadcast)?;
    send_magic_packet_to(mac, &targets)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn parse_mac_accepts_all_standard_formats_and_formats_canonically() {
        let expected = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        assert_eq!(parse_mac("AA:BB:CC:DD:EE:FF").unwrap(), expected);
        assert_eq!(parse_mac("aa:bb:cc:dd:ee:ff").unwrap(), expected);
        assert_eq!(parse_mac(" AA-BB-CC-DD-EE-FF ").unwrap(), expected);
        assert_eq!(parse_mac("aabb.ccdd.eeff").unwrap(), expected);
        assert_eq!(parse_mac("AABBCCDDEEFF").unwrap(), expected);
        assert_eq!(
            parse_mac("001122334455").unwrap(),
            [0x00, 0x11, 0x22, 0x33, 0x44, 0x55]
        );
        assert_eq!(format_mac(expected), "AA:BB:CC:DD:EE:FF");
        assert_eq!(
            format_mac([0x01, 0x0A, 0x20, 0x00, 0xFE, 0x09]),
            "01:0A:20:00:FE:09"
        );
    }

    #[test]
    fn parse_mac_rejects_malformed_inputs() {
        for bad in [
            "",
            "   ",
            "AA:BB:CC:DD:EE",
            "AA:BB:CC:DD:EE:FF:00",
            "AA:BB-CC:DD:EE:FF",
            "A:BB:CC:DD:EE:FF",
            "GG:BB:CC:DD:EE:FF",
            "AABB.CCDD.EEF",
            "AABBCCDDEEF",
            "AABBCCDDEEFF0",
            "not-a-mac",
        ] {
            assert!(parse_mac(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn build_magic_packet_has_exact_102_byte_wol_layout() {
        let mac = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC];
        let pkt = build_magic_packet(mac);
        assert_eq!(pkt.len(), MAGIC_PACKET_LEN);
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        for rep in 0..16 {
            let start = 6 + rep * 6;
            assert_eq!(&pkt[start..start + 6], &mac);
        }
    }

    #[test]
    fn parse_broadcast_targets_validates_custom_ipv4() {
        let base = parse_broadcast_targets(None).unwrap();
        assert_eq!(
            base,
            vec![
                "255.255.255.255:9".parse().unwrap(),
                "255.255.255.255:7".parse().unwrap(),
            ]
        );

        let with_subnet = parse_broadcast_targets(Some("192.168.1.255")).unwrap();
        assert_eq!(with_subnet.len(), 4);
        assert!(with_subnet.contains(&"192.168.1.255:9".parse().unwrap()));
        assert!(with_subnet.contains(&"192.168.1.255:7".parse().unwrap()));

        // Deduplicates when custom matches global broadcast.
        let dedup = parse_broadcast_targets(Some("255.255.255.255")).unwrap();
        assert_eq!(dedup.len(), 2);

        // Explicit ip:port also accepted.
        let explicit = parse_broadcast_targets(Some("127.0.0.1:40000")).unwrap();
        assert_eq!(explicit.len(), 3);
        assert!(explicit.contains(&"127.0.0.1:40000".parse().unwrap()));

        assert!(parse_broadcast_targets(Some("not-an-ip")).is_err());
    }

    #[test]
    fn send_magic_packet_delivers_exact_bytes_to_loopback_udp_socket() {
        let listener = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let addr = listener.local_addr().unwrap();

        let mac = [0xDE, 0xAD, 0xBE, 0xEF, 0x42, 0x99];
        let sent = send_magic_packet_to(mac, &[addr]).unwrap();
        assert_eq!(sent, vec![addr]);

        let mut buf = [0u8; 256];
        let (len, _) = listener.recv_from(&mut buf).unwrap();
        assert_eq!(len, MAGIC_PACKET_LEN);
        assert_eq!(&buf[..len], &build_magic_packet(mac));
    }
}
