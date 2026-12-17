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
