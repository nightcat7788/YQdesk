//! Wire encoding: one bincode configuration for every byte YQdesk puts on the wire.

use serde::Serialize;
use serde::de::DeserializeOwned;

/// The one and only bincode configuration: little endian, fixed-width integers.
///
/// Changing any part of this changes the wire format for every peer ever built.
pub fn wire_config() -> impl bincode::config::Config {
    bincode::config::standard()
        .with_fixed_int_encoding()
        .with_little_endian()
}

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("encode: {0}")]
    Encode(#[source] bincode::error::EncodeError),
    #[error("decode: {0}")]
    Decode(#[source] bincode::error::DecodeError),
}

pub fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>, WireError> {
    bincode::serde::encode_to_vec(v, wire_config()).map_err(WireError::Encode)
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError> {
    let (value, read) =
        bincode::serde::decode_from_slice(bytes, wire_config()).map_err(WireError::Decode)?;
    if read != bytes.len() {
        // bincode 2 ignores trailing bytes; the protocol does not.
        return Err(WireError::Decode(bincode::error::DecodeError::OtherString(
            "trailing bytes".into(),
        )));
    }
    Ok(value)
}
