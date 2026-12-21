//! Wire encoding: one bincode configuration for every byte YQdesk puts on the wire.

use bincode::config::{Configuration, Fixint, Limit, LittleEndian};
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

/// The same configuration with a byte limit, which only the decoder reads.
fn bounded<const LIMIT: usize>() -> Configuration<LittleEndian, Fixint, Limit<LIMIT>> {
    bincode::config::standard()
        .with_fixed_int_encoding()
        .with_little_endian()
        .with_limit::<LIMIT>()
}

/// Decodes one value from `bytes`, trusting no length prefix beyond
/// `LIMIT` bytes — the most a body of this kind may hold.
///
/// The limit is what stands between a hostile frame and the allocator.
/// bincode sizes a vector or a string from the length prefix it has just
/// read and only then fills it, so without a limit a twenty-byte frame can
/// ask for terabytes and the process aborts. With the limit, a container
/// that claims more than `LIMIT` has room for is an error before anything
/// is allocated for it. The wire bytes are the same with or without it.
pub fn decode<const LIMIT: usize, T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError> {
    let (value, read) =
        bincode::serde::decode_from_slice(bytes, bounded::<LIMIT>()).map_err(WireError::Decode)?;
    if read != bytes.len() {
        // bincode 2 ignores trailing bytes; the protocol does not.
        return Err(WireError::Decode(bincode::error::DecodeError::OtherString(
            "trailing bytes".into(),
        )));
    }
    Ok(value)
}
