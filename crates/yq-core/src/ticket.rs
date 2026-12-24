//! Connection tickets: the one-line text that hands a controlled machine's
//! address and a one-time secret to the controller.
//!
//! The text format is [`TICKET_PREFIX`] followed by URL-safe, unpadded base64
//! of the bincode-encoded [`Ticket`]. A ticket carries the iroh endpoint
//! address, a fresh 32-byte token and an expiry in Unix milliseconds; the
//! controller refuses a ticket once [`TICKET_TTL`] have passed since creation.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

use crate::protocol::{WireError, decode, encode};

/// Every ticket string starts with this marker.
pub const TICKET_PREFIX: &str = "YQ1.";

/// How long a freshly created ticket stays valid: ten minutes.
pub const TICKET_TTL: Duration = Duration::from_secs(600);

/// The most bytes a ticket's body may take: a public key, a handful of
/// addresses and a relay URL come to a few hundred.
pub const TICKET_MAX_LEN: usize = 4096;

/// The ticket body version this build writes and accepts.
const TICKET_VERSION: u16 = 1;

/// One-time connection secret handed from the controlled side to the controller.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Ticket {
    /// Body format version; only `1` is defined.
    pub version: u16,
    /// Node id and direct addresses of the side to be controlled.
    pub addr: EndpointAddr,
    /// One-time secret presented when opening the session.
    pub token: [u8; 32],
    /// Unix milliseconds after which the ticket is expired.
    pub expires_unix_ms: u64,
}

/// Hand-written `Debug`: the derived one prints the 32-byte token — a live
/// secret — and `Debug` output ends up in persistent logs. The token is
/// shown as `<redacted>`; every other field formats exactly as the derive did.
impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticket")
            .field("version", &self.version)
            .field("addr", &self.addr)
            .field("token", &"<redacted>")
            .field("expires_unix_ms", &self.expires_unix_ms)
            .finish()
    }
}

/// Everything that can go wrong while creating or reading a ticket.
#[derive(Debug, thiserror::Error)]
pub enum TicketError {
    /// The text does not start with [`TICKET_PREFIX`].
    #[error("missing \"YQ1.\" prefix")]
    Prefix,
    /// The base64 body is malformed.
    #[error("base64: {0}")]
    Base64(#[source] base64::DecodeError),
    /// The decoded bytes are not a valid ticket body.
    #[error("decode: {0}")]
    Decode(#[source] bincode::error::DecodeError),
    /// The body carries a ticket version this build does not know.
    #[error("unsupported ticket version: {0}")]
    Version(u16),
    /// The system clock is set before the Unix epoch.
    #[error("system clock is before the unix epoch")]
    Clock,
    /// The operating system's random source failed.
    ///
    /// Carried by value: getrandom 0.2's `Error` implements `Display` but not
    /// `std::error::Error`, so it cannot be attached as a `#[source]`.
    #[error("random source: {0}")]
    Random(getrandom::Error),
}

/// Draws a fresh 32-byte one-time token from the operating system's random source.
pub fn generate_token() -> Result<[u8; 32], TicketError> {
    let mut token = [0u8; 32];
    getrandom::getrandom(&mut token).map_err(TicketError::Random)?;
    Ok(token)
}

/// Creates a ticket valid for `ttl` starting now.
///
/// Returns [`TicketError::Clock`] when the system clock is before the Unix epoch.
pub fn new_ticket(
    addr: EndpointAddr,
    token: [u8; 32],
    ttl: Duration,
) -> Result<Ticket, TicketError> {
    let now_ms = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| TicketError::Clock)?
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
    Ok(Ticket {
        version: TICKET_VERSION,
        addr,
        token,
        expires_unix_ms: now_ms.saturating_add(ttl_ms),
    })
}

impl Ticket {
    /// Renders the ticket as the one-line text a person copies and pastes.
    ///
    /// The only fallible step, the wire encoding, cannot fail here: encoding
    /// this struct into a `Vec` involves no I/O and no configured size limit,
    /// so a panic is the honest answer to a state that cannot be produced.
    pub fn encode_to_string(&self) -> String {
        let bytes = encode(self).expect("encoding an in-memory Ticket cannot fail");
        let mut text = String::from(TICKET_PREFIX);
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode_string(bytes, &mut text);
        text
    }

    /// Reads back a ticket produced by [`Ticket::encode_to_string`].
    ///
    /// Checks, in order: the [`TICKET_PREFIX`], the base64 body, the wire
    /// decoding and finally the body version.
    pub fn decode_from_string(s: &str) -> Result<Ticket, TicketError> {
        let body = s.strip_prefix(TICKET_PREFIX).ok_or(TicketError::Prefix)?;
        // Cap encoded base64 length BEFORE allocating the decode buffer.
        let max_b64_len = TICKET_MAX_LEN.div_ceil(3) * 4;
        if body.len() > max_b64_len {
            return Err(TicketError::Decode(
                bincode::error::DecodeError::LimitExceeded,
            ));
        }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(body)
            .map_err(TicketError::Base64)?;
        let ticket: Ticket = decode::<TICKET_MAX_LEN, _>(&bytes).map_err(|error| match error {
            WireError::Decode(error) => TicketError::Decode(error),
            WireError::Encode(_) => TicketError::Decode(bincode::error::DecodeError::Other(
                "unexpected encode error during decode",
            )),
        })?;
        if ticket.version != TICKET_VERSION {
            return Err(TicketError::Version(ticket.version));
        }
        Ok(ticket)
    }

    /// True once `now_unix_ms` is strictly past this ticket's expiry.
    pub fn is_expired(&self, now_unix_ms: u64) -> bool {
        now_unix_ms > self.expires_unix_ms
    }
}
