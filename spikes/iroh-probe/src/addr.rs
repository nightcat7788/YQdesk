//! Address serialization: the host writes its address to a file, the
//! controller reads it back.

use iroh::EndpointAddr;

/// Encodes an `EndpointAddr` for transfer between probe processes.
///
/// iroh 1.7's `EndpointAddr` implements neither `Display` nor `FromStr`
/// (only `TransportAddr` and `CustomAddr` do), so the plan's fallback
/// applies: the address is serialized as JSON.
pub fn encode_addr(addr: &EndpointAddr) -> Result<String, String> {
    serde_json::to_string(addr).map_err(|e| format!("encode addr: {e}"))
}

/// Decodes an `EndpointAddr` from the output of [`encode_addr`].
pub fn decode_addr(s: &str) -> Result<EndpointAddr, String> {
    serde_json::from_str(s).map_err(|e| format!("decode addr: {e}"))
}

/// Removes every non-relay address from `addr` (`--relay-only`): the dial is
/// then forced through a relay, because no direct candidate remains.
///
/// Errors when the address holds no relay URL at all (e.g. the host was
/// started with `--relay disabled`): dialing such a stripped address would
/// not test the relay path, so refusing is safer than silently measuring
/// something else.
pub fn force_relay_only(mut addr: EndpointAddr) -> Result<EndpointAddr, String> {
    addr.addrs.retain(|a| a.is_relay());
    if !addr.addrs.iter().any(|a| a.is_relay()) {
        return Err(
            "--relay-only set but the host address has no relay URL; start the host with \
             --relay (default or the same relay URL) so the dial can be forced through it"
                .to_string(),
        );
    }
    Ok(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::{SecretKey, TransportAddr};

    #[test]
    fn relay_only_strips_direct_addresses() {
        let id = SecretKey::generate().public();
        let url: iroh::RelayUrl = "http://127.0.0.1:3340".parse().unwrap();
        let addr = EndpointAddr::from_parts(
            id,
            [
                TransportAddr::Ip("192.168.1.10:5000".parse().unwrap()),
                TransportAddr::Relay(url.clone()),
                TransportAddr::Ip("10.0.0.2:5001".parse().unwrap()),
            ],
        );
        let stripped = force_relay_only(addr).unwrap();
        assert_eq!(stripped.addrs.len(), 1);
        assert!(stripped.addrs.iter().next().unwrap().is_relay());
    }

    #[test]
    fn relay_only_rejects_an_address_without_relay() {
        let id = SecretKey::generate().public();
        let addr = EndpointAddr::from_parts(
            id,
            [TransportAddr::Ip("192.168.1.10:5000".parse().unwrap())],
        );
        assert!(force_relay_only(addr).is_err());
    }
}
