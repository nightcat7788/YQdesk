//! A length prefix that comes from the peer bounds what a parser reads,
//! never what it allocates.
//!
//! Every body below is honest except for one inner length that claims
//! 32 TiB. bincode sizes a vector or a string from the length prefix it has
//! just read and only then fills it, so a decoder without a limit hands that
//! claim straight to the allocator and the process aborts. These parsers
//! run on both ends before any token is checked.

use base64::Engine as _;
use iroh::{EndpointAddr, RelayUrl, SecretKey, TransportAddr};
use yq_core::protocol::{
    CLIPBOARD_MAX_LEN, CONTROL_MAX_LEN, Capabilities, ClipboardMessage, ControlMessage,
    INPUT_MAX_LEN, InputEvent, InputKind, PROTOCOL_VERSION, decode_clipboard, decode_control,
    decode_input, encode_clipboard, encode_control, encode_input,
};
use yq_core::ticket::{TICKET_MAX_LEN, TICKET_PREFIX, TICKET_TTL, Ticket, new_ticket};

/// 2^45, little endian: what bincode's fixed-int mode reads a length as.
const HUGE: [u8; 8] = [0, 0, 0, 0, 0, 0x20, 0, 0];
const TEXT: &str = "来自对端的文字";

fn at(needle: &[u8], haystack: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("the honest frame contains the marker")
}

/// `frame` with the length prefix that follows `marker` made huge.
fn lying_after(marker: &[u8], frame: &[u8]) -> Vec<u8> {
    let mut lied = frame.to_vec();
    let start = at(marker, frame) + marker.len();
    lied[start..start + 8].copy_from_slice(&HUGE);
    lied
}

/// `frame` with the length prefix that precedes `marker` made huge.
fn lying_before(marker: &[u8], frame: &[u8]) -> Vec<u8> {
    let mut lied = frame.to_vec();
    let start = at(marker, frame) - 8;
    lied[start..start + 8].copy_from_slice(&HUGE);
    lied
}

#[test]
fn a_hello_whose_capability_list_lies_is_unknown() {
    let token = [0xA5u8; 32];
    let hello = ControlMessage::Hello {
        version: PROTOCOL_VERSION,
        token,
        capabilities: Capabilities {
            codecs: vec![0, 1],
            max_width: 3840,
            max_height: 2160,
        },
        permission: 0,
    };
    let frame = encode_control(&hello).expect("a test message encodes");
    assert_eq!(decode_control(&frame).ok(), Some(hello));
    let lied = lying_after(&token, &frame);
    assert!(decode_control(&lied).is_err());
}

#[test]
fn an_input_event_whose_text_lies_is_unknown() {
    let event = InputEvent {
        seq: 7,
        t_ns: 9,
        kind: InputKind::Text(TEXT.into()),
    };
    let frame = encode_input(&event).expect("a test event encodes");
    assert_eq!(decode_input(&frame).ok().as_ref(), Some(&event));
    let lied = lying_before(TEXT.as_bytes(), &frame);
    assert!(decode_input(&lied).is_err());
}

#[test]
fn a_clipboard_message_whose_text_lies_is_unknown() {
    let message = ClipboardMessage::Text(TEXT.into());
    let frame = encode_clipboard(&message).expect("a test message encodes");
    assert_eq!(decode_clipboard(&frame).ok().as_ref(), Some(&message));
    let lied = lying_before(TEXT.as_bytes(), &frame);
    assert!(decode_clipboard(&lied).is_err());
}

#[test]
fn a_ticket_whose_relay_url_lies_is_an_error() {
    let mut addr = EndpointAddr::new(SecretKey::from([9u8; 32]).public());
    let url: RelayUrl = "https://example.com".parse().expect("a test URL parses");
    addr.addrs.insert(TransportAddr::Relay(url));
    let ticket = new_ticket(addr, [3; 32], TICKET_TTL).expect("a test ticket is created");
    let text = ticket.encode_to_string();
    assert!(Ticket::decode_from_string(&text).is_ok());
    // A real ticket is a few hundred bytes; the limit leaves room to grow.
    assert!(text.len() * 4 < TICKET_MAX_LEN);

    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&text[TICKET_PREFIX.len()..])
        .expect("the ticket body is base64");
    let lied = lying_before(b"https://example.com/", &bytes);
    let mut text = String::from(TICKET_PREFIX);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode_string(&lied, &mut text);
    assert!(Ticket::decode_from_string(&text).is_err());
}

#[test]
fn a_body_that_fills_its_limit_still_decodes() {
    // An input body is a variant, a sequence number, a timestamp and the
    // text's length before the text itself.
    let event = InputEvent {
        seq: 1,
        t_ns: 1,
        kind: InputKind::Text("x".repeat(INPUT_MAX_LEN - 24)),
    };
    let frame = encode_input(&event).expect("a test event encodes");
    assert_eq!(frame.len(), INPUT_MAX_LEN + 4);
    assert_eq!(decode_input(&frame).ok().as_ref(), Some(&event));

    // A control body is a variant, a version, the token, the list's length,
    // two extents and a permission byte before the list itself ends.
    let hello = ControlMessage::Hello {
        version: PROTOCOL_VERSION,
        token: [7; 32],
        capabilities: Capabilities {
            codecs: vec![0; CONTROL_MAX_LEN - 51],
            max_width: 0,
            max_height: 0,
        },
        permission: 0,
    };
    let frame = encode_control(&hello).expect("a test message encodes");
    assert_eq!(frame.len(), CONTROL_MAX_LEN + 4);
    assert_eq!(decode_control(&frame).ok(), Some(hello));

    let message = ClipboardMessage::Text("y".repeat(CLIPBOARD_MAX_LEN - 12));
    let frame = encode_clipboard(&message).expect("a test message encodes");
    assert_eq!(frame.len(), CLIPBOARD_MAX_LEN + 4);
    assert_eq!(decode_clipboard(&frame).ok().as_ref(), Some(&message));
}

#[test]
fn video_frame_header_bounds_cap_payload_at_16_mib_and_dimensions_at_8192() {
    use yq_core::protocol::{
        FLAG_KEYFRAME, FrameHeader, MAX_VIDEO_FRAME_BYTES, MAX_VIDEO_FRAME_DIM,
    };

    assert_eq!(MAX_VIDEO_FRAME_BYTES, 16 * 1024 * 1024);
    assert_eq!(MAX_VIDEO_FRAME_DIM, 8192);

    let valid = FrameHeader {
        seq: 1,
        capture_ns: 42,
        codec: 0,
        flags: FLAG_KEYFRAME,
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: MAX_VIDEO_FRAME_BYTES,
    };
    assert!(valid.validate_video_bounds().is_ok());

    let mut huge_payload = valid.clone();
    huge_payload.payload_len = MAX_VIDEO_FRAME_BYTES + 1;
    assert!(huge_payload.validate_video_bounds().is_err());

    let mut zero_w = valid.clone();
    zero_w.width = 0;
    assert!(zero_w.validate_video_bounds().is_err());

    let mut huge_h = valid;
    huge_h.height = MAX_VIDEO_FRAME_DIM + 1;
    assert!(huge_h.validate_video_bounds().is_err());
}
