use iroh::{EndpointAddr, SecretKey, TransportAddr};
use std::time::{SystemTime, UNIX_EPOCH};
use yq_core::ticket::*;

fn sample_addr() -> EndpointAddr {
    EndpointAddr::from_parts(
        SecretKey::generate().public(),
        [TransportAddr::Ip("127.0.0.1:5000".parse().unwrap())],
    )
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[test]
fn roundtrip_preserves_every_field() {
    let ticket = new_ticket(sample_addr(), [5u8; 32], TICKET_TTL).unwrap();
    let back = Ticket::decode_from_string(&ticket.encode_to_string()).unwrap();
    assert_eq!(back, ticket);
}

#[test]
fn prefix_is_required() {
    assert!(matches!(
        Ticket::decode_from_string("ABCD"),
        Err(TicketError::Prefix)
    ));
}

#[test]
fn garbage_is_rejected() {
    assert!(Ticket::decode_from_string("YQ1.%%%%").is_err());
}

#[test]
fn expiry_is_detected() {
    let before = unix_ms();
    let ticket = new_ticket(sample_addr(), [0u8; 32], TICKET_TTL).unwrap();
    assert!(ticket.expires_unix_ms >= before + TICKET_TTL.as_millis() as u64);
    assert!(!ticket.is_expired(before + 599_000));
    assert!(ticket.is_expired(before + 601_000));
}

#[test]
fn token_is_32_random_bytes() {
    assert_ne!(generate_token().unwrap(), generate_token().unwrap());
}
