mod common;
use common::*;
use std::path::PathBuf;

use yq_core::protocol::input::*;
use yq_core::protocol::{ALPN, StreamKind};

fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
        .join(name)
}

fn check_snapshot(name: &str, bytes: &[u8]) {
    let path = snapshot_path(name);
    if std::env::var("YQ_BLESS").is_ok() {
        std::fs::write(&path, bytes).unwrap();
    }
    assert_eq!(
        bytes,
        std::fs::read(&path).unwrap(),
        "{name} drifted from its frozen snapshot"
    );
}

fn event(seq: u32, t_ns: u64, kind: InputKind) -> InputEvent {
    InputEvent { seq, t_ns, kind }
}

#[test]
fn input_events_round_trip_and_match_their_snapshots() {
    let cases: [(&str, InputEvent); 4] = [
        (
            "input_key_down_v1.bin",
            event(
                1,
                2,
                InputKind::KeyDown {
                    scan: 0x1E,
                    extended: false,
                },
            ),
        ),
        (
            "input_mouse_button_v1.bin",
            event(
                7,
                9,
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: 32768,
                    y: 65535,
                },
            ),
        ),
        (
            "input_wheel_v1.bin",
            event(
                7,
                9,
                InputKind::Wheel {
                    dx: -120,
                    dy: 240,
                    x: 0,
                    y: 1,
                },
            ),
        ),
        (
            "input_text_v1.bin",
            event(7, 9, InputKind::Text("你好".into())),
        ),
    ];
    for (name, expected) in &cases {
        let frame = encode_input(expected).unwrap();
        check_snapshot(name, &frame);
        assert_eq!(decode_input(&frame).unwrap(), *expected);
    }
}

#[test]
fn input_frames_are_bounded_and_closed_on_bad_length() {
    assert!(matches!(
        decode_input(&(INPUT_MAX_LEN as u32 + 1).to_le_bytes()),
        Err(FrameError::TooLarge)
    ));

    let frame = encode_input(&event(1, 1, InputKind::ReleaseAll)).unwrap();
    // 正文被截掉：这条流到此为止。
    assert!(matches!(
        decode_input(&frame[..frame.len() - 1]),
        Err(FrameError::Closed)
    ));
    // 声明的长度和正文一致，但正文后面多一个字节：不是一个已知的事件。
    let mut trailing = frame.clone();
    let len = u32::from_le_bytes(trailing[..4].try_into().unwrap()) + 1;
    trailing[..4].copy_from_slice(&len.to_le_bytes());
    trailing.push(0);
    assert!(matches!(decode_input(&trailing), Err(FrameError::Unknown)));
    // 变体号超出已知的：未知事件，不断连接。
    let mut unknown = encode_input(&event(1, 1, InputKind::ReleaseAll)).unwrap();
    *unknown.last_mut().unwrap() = 99;
    assert!(matches!(decode_input(&unknown), Err(FrameError::Unknown)));
}

#[test]
fn move_datagram_layout_is_frozen() {
    let bytes = encode_move_datagram(0x0102_0304, 0x0102_0304_0506_0708, 0x1122, 0x3344);
    assert_eq!(MOVE_DATAGRAM_LEN, 17);
    assert_eq!(
        bytes,
        [
            1, 4, 3, 2, 1, 8, 7, 6, 5, 4, 3, 2, 1, 0x22, 0x11, 0x44, 0x33
        ]
    );
    assert_eq!(
        decode_move_datagram(&bytes),
        Some(MoveDatagram {
            seq: 0x0102_0304,
            t_ns: 0x0102_0304_0506_0708,
            x: 0x1122,
            y: 0x3344
        })
    );
    assert_eq!(decode_move_datagram(&bytes[..16]), None);
    assert_eq!(decode_move_datagram(&[2; 17]), None); // 未知标记：丢弃
}

#[test]
fn clipboard_messages_round_trip_and_match_their_snapshot() {
    let msg = ClipboardMessage::Text("来自被控端".into());
    let frame = encode_clipboard(&msg).unwrap();
    check_snapshot("clipboard_text_v1.bin", &frame);
    assert_eq!(decode_clipboard(&frame).unwrap(), msg);
    assert!(matches!(
        decode_clipboard(&(CLIPBOARD_MAX_LEN as u32 + 1).to_le_bytes()),
        Err(FrameError::TooLarge)
    ));
    let mut unknown = encode_clipboard(&ClipboardMessage::Text("a".into())).unwrap();
    unknown[4] = 99; // 变体号超出已知的
    assert!(matches!(
        decode_clipboard(&unknown),
        Err(FrameError::Unknown)
    ));

    // V4 Phase 2 append-only virtual clipboard variants round-trip within CLIPBOARD_MAX_LEN.
    let virtual_cases = [
        ClipboardMessage::VirtualEntriesOffer {
            batch_id: 101,
            entries: vec![
                yq_core::protocol::ClipboardVirtualEntry {
                    rel_path: "Docs".into(),
                    size: 0,
                    is_dir: true,
                },
                yq_core::protocol::ClipboardVirtualEntry {
                    rel_path: "Docs/spec.pdf".into(),
                    size: 1_048_576,
                    is_dir: false,
                },
            ],
        },
        ClipboardMessage::VirtualStreamRequest {
            stream_id: 7,
            batch_id: 101,
            entry_index: 1,
            credits: 16,
        },
        ClipboardMessage::VirtualStreamCredit {
            stream_id: 7,
            credits: 4,
        },
        ClipboardMessage::VirtualStreamChunk {
            stream_id: 7,
            data: vec![0xAB; yq_core::protocol::CLIPBOARD_VIRTUAL_CHUNK_MAX],
            eof: true,
        },
        ClipboardMessage::VirtualStreamCancel { stream_id: 7 },
        ClipboardMessage::VirtualStreamError {
            stream_id: 7,
            message: "批次已过期".into(),
        },
    ];
    for (offset, vc) in virtual_cases.iter().enumerate() {
        let vf = encode_clipboard(vc).unwrap();
        assert_eq!(&vf[4..8], &((4 + offset) as u32).to_le_bytes());
        assert!(vf.len() <= CLIPBOARD_MAX_LEN + 4);
        assert_eq!(&decode_clipboard(&vf).unwrap(), vc);
    }
}

#[tokio::test]
async fn input_frames_travel_on_a_loopback_stream() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let server = tokio::spawn(async move {
        let conn = controlled
            .endpoint
            .accept()
            .await
            .unwrap()
            .accept()
            .unwrap()
            .await
            .unwrap();
        let mut recv = conn.accept_uni().await.unwrap();
        let mut kind = [0u8; 1];
        recv.read_exact(&mut kind).await.unwrap();
        assert_eq!(kind[0], StreamKind::Input as u8);
        let got = [
            read_input(&mut recv).await.unwrap(),
            read_input(&mut recv).await.unwrap(),
        ];
        (got, conn, controlled)
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let mut send = conn.open_uni().await.unwrap();
    send.write_all(&[StreamKind::Input as u8]).await.unwrap();
    let events = [
        event(
            1,
            10,
            InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
        ),
        event(
            2,
            11,
            InputKind::KeyUp {
                scan: 0x1E,
                extended: false,
            },
        ),
    ];
    for e in &events {
        write_input(&mut send, e).await.unwrap();
    }
    let (got, _conn, _controlled) = server.await.unwrap();
    assert_eq!(got, events);
}

#[test]
fn gamepad_state_input_round_trips_and_rejects_corrupted_frames() {
    let gp = event(
        42,
        123_456,
        InputKind::GamepadState {
            pad_index: 2,
            buttons: yq_core::gamepad::A | yq_core::gamepad::RIGHT_SHOULDER,
            left_trigger: 128,
            right_trigger: 255,
            thumb_lx: -16_000,
            thumb_ly: 32_000,
            thumb_rx: 512,
            thumb_ry: -32_768,
        },
    );
    let frame = encode_input(&gp).unwrap();
    assert_eq!(decode_input(&frame).unwrap(), gp);
    // Truncated body -> Closed
    assert!(matches!(
        decode_input(&frame[..frame.len() - 1]),
        Err(FrameError::Closed)
    ));
    // Mutated variant index -> Unknown
    let mut bad = frame.clone();
    bad[16] = 99;
    assert!(matches!(decode_input(&bad), Err(FrameError::Unknown)));
}
