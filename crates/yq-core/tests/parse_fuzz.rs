//! Every parser of network data, fed random and mutated input from a fixed
//! seed: none of them may panic, hang or allocate by an attacker's say-so.
//!
//! The default round count keeps the whole file under two seconds in the
//! gate; CI raises it with `YQ_FUZZ_ROUNDS` (see `.github/workflows/ci.yml`).
//! Each parser gets pure random bytes and honest messages that are mutated
//! in the ways a broken or hostile peer produces: a flipped bit, a
//! truncation, trailing bytes, and a length prefix that lies in either
//! direction.
use std::time::Instant;

use iroh::SecretKey;
use yq_core::protocol::{
    AudioDatagram, CONTROL_MAX_LEN, ClipboardMessage, Codec, ColorMode, ControlMessage,
    CursorShape, FRAME_HEADER_LEN, FrameHeader, InputEvent, InputKind, MAX_TOTAL_SHARDS,
    MouseButton, MoveDatagram, QualityTier, ReceiverReport, SHARD_HEADER_LEN, SenderStats,
    ShardHeader, StreamReport, VirtualDisplayMode, decode_audio_datagram, decode_clipboard,
    decode_control, decode_input, decode_move_datagram, encode_audio_datagram, encode_clipboard,
    encode_control, encode_input, encode_move_datagram, wire::decode,
};
use yq_core::ticket::{TICKET_TTL, Ticket, new_ticket};

/// Rounds per parser in this run: the default, or `YQ_FUZZ_ROUNDS` when it
/// parses to a positive number.
fn rounds() -> usize {
    std::env::var("YQ_FUZZ_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|rounds: &usize| *rounds > 0)
        .unwrap_or(50_000)
}

/// SplitMix64: tiny, public domain, the same on every platform — the
/// generator the impaired link uses too.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0x0BF5_8476_D1CE_4E5B);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    fn byte(&mut self) -> u8 {
        (self.next_u64() >> 24) as u8
    }

    fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        (0..self.below(max_len + 1)).map(|_| self.byte()).collect()
    }

    /// One of the four mutations, applied in place.
    fn mutate(&mut self, bytes: &mut Vec<u8>) {
        match self.below(5) {
            0 if !bytes.is_empty() => {
                let at = self.below(bytes.len());
                bytes[at] ^= 1 << self.below(8);
            }
            1 => bytes.truncate(self.below(bytes.len() + 1)),
            2 => bytes.extend(self.bytes(64)),
            // A length prefix that lies: far too large, or short of the body.
            3 if bytes.len() >= 4 => {
                let lie: [u8; 4] = if self.below(2) == 0 {
                    u32::MAX.to_le_bytes()
                } else {
                    (self.below(1 << 20) as u32).to_le_bytes()
                };
                bytes[..4].copy_from_slice(&lie);
            }
            _ => {}
        }
    }
}

/// Runs `probe` for `rounds` rounds from `seed`; the clock only reports.
fn fuzz<T>(name: &str, seed: u64, mut probe: impl FnMut(&mut Rng) -> T) {
    let rounds = rounds();
    let mut rng = Rng(seed);
    let started = Instant::now();
    for _ in 0..rounds {
        probe(&mut rng);
    }
    let per_micros = started.elapsed().as_micros() as f64 / rounds as f64;
    println!("{name}: {rounds} rounds, {per_micros:.2} µs per round");
}

/// One length-prefixed frame to hand a parser: pure random bytes, an honest
/// one, or an honest one with trailing bytes — and half the time mutated.
fn mixed_frame(rng: &mut Rng, honest: &[Vec<u8>]) -> Vec<u8> {
    let mut frame = match rng.below(3) {
        0 => rng.bytes(80),
        1 => honest[rng.below(honest.len())].clone(),
        _ => {
            let mut frame = honest[rng.below(honest.len())].clone();
            frame.extend(rng.bytes(200));
            frame
        }
    };
    if rng.below(2) == 0 {
        rng.mutate(&mut frame);
    }
    frame
}

#[test]
fn control_messages_take_any_bytes() {
    fuzz("wire::decode::<ControlMessage>", 0x5951_0001, |rng| {
        let bytes = rng.bytes(200);
        let _ = decode::<CONTROL_MAX_LEN, ControlMessage>(&bytes);
    });
}

#[test]
fn control_frames_take_broken_and_lying_input() {
    let messages = [
        ControlMessage::Ping { t1: 7 },
        ControlMessage::KeyframeRequest { after_seq: 99 },
        ControlMessage::ReceiverReport(ReceiverReport {
            received: 300,
            decoded: 290,
            dropped_stale: 2,
            late: 8,
            last_decoded_seq: 299,
        }),
        ControlMessage::SenderStats(SenderStats {
            target_bitrate_kbps: 8000,
            encode_us_p50: 8000,
            queue_us_p50: 1200,
            sent_fps: 59.5,
            dropped_unsent: 1,
            uni_open_waits: 0,
        }),
        // 计划 3A：接收端的流级账目（六个字段都取非零值）。
        ControlMessage::StreamReport(StreamReport {
            completed_bytes: 1_234_567,
            late_holed: 3,
            late_starved: 11,
            last_keyframe_seq: 900,
            fec_recovered: 5,
            parity_bytes: 4096,
        }),
        ControlMessage::SetQualityTier {
            tier: QualityTier::Original,
        },
        ControlMessage::QualityTierApplied {
            tier: QualityTier::Hd,
            target_bitrate_kbps: 8_000,
        },
        ControlMessage::SetPrivacyMode { enabled: true },
        ControlMessage::PrivacyModeState {
            enabled: false,
            reason: "被控端按 Ctrl+Alt+P 退出了隐私屏".into(),
        },
        ControlMessage::SetVideoPaused { paused: true },
        ControlMessage::TerminalOpen {
            term_id: 1,
            cols: 120,
            rows: 32,
        },
        ControlMessage::TerminalOpened {
            term_id: 1,
            shell: "powershell".into(),
        },
        ControlMessage::TerminalRefused {
            term_id: 1,
            reason: "只读观摩模式不允许打开远程终端".into(),
        },
        ControlMessage::TerminalData {
            term_id: 1,
            data: b"echo ok\n".to_vec(),
        },
        ControlMessage::TerminalResize {
            term_id: 1,
            cols: 80,
            rows: 24,
        },
        ControlMessage::TerminalClose { term_id: 1 },
        ControlMessage::TerminalExited {
            term_id: 1,
            exit_code: 0,
        },
        ControlMessage::WolRelayRequest {
            mac: [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF],
            broadcast: "192.168.1.255".into(),
        },
        ControlMessage::WolRelayResult {
            ok: true,
            message: "ok".into(),
        },
        ControlMessage::SetColorMode {
            mode: ColorMode::Yuv444,
        },
        ControlMessage::ColorModeApplied {
            mode: ColorMode::Yuv420,
            reason: "fallback".into(),
        },
        ControlMessage::SetTargetFps { fps: 120 },
        ControlMessage::TargetFpsApplied { fps: 144 },
        ControlMessage::SetGamepadEnabled { enabled: true },
        ControlMessage::GamepadBackendState {
            enabled: true,
            backend: "fallback".into(),
            reason: "ViGEmBus absent".into(),
        },
        ControlMessage::ClipboardStageFiles {
            batch_id: 99,
            transfer_ids: vec![[0x11; 16], [0x22; 16]],
        },
        ControlMessage::ClipboardFilesMounted {
            batch_id: 99,
            ok: true,
            message: "mounted".into(),
        },
        ControlMessage::CursorState {
            shape: CursorShape::Hidden,
            locked: true,
        },
        ControlMessage::SystemHealth {
            summary: "16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天".into(),
        },
        ControlMessage::SetVirtualDisplay {
            mode: VirtualDisplayMode::ExtendSecond,
            width: 2560,
            height: 1600,
            refresh_hz: 120,
        },
        ControlMessage::VirtualDisplayState {
            mode: VirtualDisplayMode::MatchClient,
            driver_ready: true,
            active_display_id: 1,
            width: 1920,
            height: 1200,
            message: "已自适应匹配分辨率 1920×1200 @ 60Hz".into(),
        },
        ControlMessage::AgentRequest {
            request_id: 77,
            op: yq_core::protocol::AgentOp::UiTree {
                hwnd: 0x1024,
                max_depth: 5,
            },
        },
        ControlMessage::AgentResponseChunk {
            request_id: 77,
            ok: true,
            offset: 0,
            total_len: 3,
            eof: true,
            payload: vec![0x04, b'{', b'}'],
        },
    ];
    let honest: Vec<Vec<u8>> = messages
        .iter()
        .map(|message| encode_control(message).expect("a test message encodes"))
        .collect();
    // "Never panics" is only worth something for a parser that is not simply
    // refusing everything: the honest frames must come back as sent.
    for (message, frame) in messages.iter().zip(&honest) {
        assert_eq!(decode_control(frame).ok().as_ref(), Some(message));
    }
    fuzz("decode_control", 0x5951_0002, |rng| {
        let frame = mixed_frame(rng, &honest);
        let _ = decode_control(&frame);
    });
}

#[test]
fn frame_headers_take_any_27_bytes() {
    fuzz("FrameHeader::decode", 0x5951_0003, |rng| {
        let mut bytes = [0u8; FRAME_HEADER_LEN];
        for byte in &mut bytes {
            *byte = rng.byte();
        }
        let _ = FrameHeader::decode(&bytes);
    });
}

#[test]
fn tickets_take_random_text_and_mutated_tickets() {
    let alphabet: &[u8] =
        b"YQ1.0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-_=/+ ";
    let honest = [
        new_ticket(
            iroh::EndpointAddr::new(SecretKey::from([9u8; 32]).public()),
            [3; 32],
            TICKET_TTL,
        ),
        new_ticket(
            iroh::EndpointAddr::new(SecretKey::from([7u8; 32]).public()),
            [5; 32],
            TICKET_TTL,
        ),
    ]
    .into_iter()
    .map(|ticket| ticket.expect("a test ticket is created").encode_to_string())
    .collect::<Vec<_>>();
    fuzz("Ticket::decode_from_string", 0x5951_0004, |rng| {
        let text = match rng.below(3) {
            0 => (0..rng.below(400))
                .map(|_| alphabet[rng.below(alphabet.len())] as char)
                .collect::<String>(),
            1 => {
                let ticket = &honest[rng.below(honest.len())];
                ticket[..rng.below(ticket.len())].to_string()
            }
            _ => {
                let mut text = honest[rng.below(honest.len())].clone();
                if !text.is_empty() {
                    let at = rng.below(text.len());
                    let one = (alphabet[rng.below(alphabet.len())] as char).to_string();
                    text.replace_range(at..=at, &one);
                }
                text
            }
        };
        let _ = Ticket::decode_from_string(&text);
    });
}

#[test]
fn every_codec_byte_has_a_defined_answer() {
    for byte in 0..=255u8 {
        let _ = Codec::from_u8(byte);
    }
}

fn event(seq: u32, t_ns: u64, kind: InputKind) -> InputEvent {
    InputEvent { seq, t_ns, kind }
}

#[test]
fn input_frames_take_broken_and_lying_input() {
    let events = [
        event(
            1,
            2,
            InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
        ),
        event(
            2,
            3,
            InputKind::KeyUp {
                scan: 0x1E,
                extended: true,
            },
        ),
        event(3, 4, InputKind::MouseMove { x: 32768, y: 65535 }),
        event(
            4,
            5,
            InputKind::MouseButton {
                button: MouseButton::X2,
                down: true,
                x: 0,
                y: 1,
            },
        ),
        event(
            5,
            6,
            InputKind::Wheel {
                dx: -120,
                dy: 240,
                x: 9,
                y: 10,
            },
        ),
        event(6, 7, InputKind::Text("你好，YQdesk".into())),
        event(7, 8, InputKind::ReleaseAll),
        event(8, 9, InputKind::PointerMode { relative: true }),
        event(9, 10, InputKind::MouseRel { dx: -12, dy: 24 }),
        event(
            10,
            11,
            InputKind::GamepadState {
                pad_index: 1,
                buttons: 0xF001,
                left_trigger: 120,
                right_trigger: 255,
                thumb_lx: -12345,
                thumb_ly: 23456,
                thumb_rx: -1,
                thumb_ry: 32767,
            },
        ),
    ];
    let honest: Vec<Vec<u8>> = events
        .iter()
        .map(|event| encode_input(event).expect("a test event encodes"))
        .collect();
    for (event, frame) in events.iter().zip(&honest) {
        assert_eq!(decode_input(frame).ok().as_ref(), Some(event));
    }
    fuzz("decode_input", 0x5951_0005, |rng| {
        let frame = mixed_frame(rng, &honest);
        let _ = decode_input(&frame);
    });
}

#[test]
fn clipboard_frames_take_broken_and_lying_input() {
    let messages = [
        ClipboardMessage::Text(String::new()),
        ClipboardMessage::Text("来自被控端".into()),
        ClipboardMessage::Text("x".repeat(2000)),
        ClipboardMessage::ImageChunk {
            image_id: 1,
            width: 64,
            height: 64,
            total_len: 16,
            offset: 0,
            data: vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4],
        },
        ClipboardMessage::Files {
            batch_id: 2,
            files: vec![yq_core::protocol::ClipboardFileItem {
                path: r"C:\Users\Alice\doc.pdf".into(),
                name: "doc.pdf".into(),
                size: 4096,
            }],
        },
        ClipboardMessage::Entries {
            batch_id: 3,
            entries: vec![
                yq_core::protocol::ClipboardFsEntry {
                    path: r"C:\Users\Alice\Project".into(),
                    name: "Project".into(),
                    size: 16_384,
                    is_dir: true,
                },
                yq_core::protocol::ClipboardFsEntry {
                    path: r"C:\Users\Alice\note.txt".into(),
                    name: "note.txt".into(),
                    size: 128,
                    is_dir: false,
                },
            ],
        },
        ClipboardMessage::VirtualEntriesOffer {
            batch_id: 4,
            entries: vec![yq_core::protocol::ClipboardVirtualEntry {
                rel_path: "Project/note.txt".into(),
                size: 128,
                is_dir: false,
            }],
        },
        ClipboardMessage::VirtualStreamRequest {
            stream_id: 9,
            batch_id: 4,
            entry_index: 0,
            credits: 16,
        },
        ClipboardMessage::VirtualStreamCredit {
            stream_id: 9,
            credits: 2,
        },
        ClipboardMessage::VirtualStreamChunk {
            stream_id: 9,
            data: vec![1, 2, 3, 4],
            eof: true,
        },
        ClipboardMessage::VirtualStreamCancel { stream_id: 9 },
        ClipboardMessage::VirtualStreamError {
            stream_id: 9,
            message: "reparse refused".into(),
        },
    ];
    let honest: Vec<Vec<u8>> = messages
        .iter()
        .map(|message| encode_clipboard(message).expect("a test message encodes"))
        .collect();
    for (message, frame) in messages.iter().zip(&honest) {
        assert_eq!(decode_clipboard(frame).ok().as_ref(), Some(message));
    }
    fuzz("decode_clipboard", 0x5951_0006, |rng| {
        let frame = mixed_frame(rng, &honest);
        let _ = decode_clipboard(&frame);
    });
}

#[test]
fn move_datagrams_take_any_bytes() {
    let honest = encode_move_datagram(0x0102_0304, 0x0102_0304_0506_0708, 0x1122, 0x3344);
    assert_eq!(
        decode_move_datagram(&honest),
        Some(MoveDatagram {
            seq: 0x0102_0304,
            t_ns: 0x0102_0304_0506_0708,
            x: 0x1122,
            y: 0x3344,
        })
    );
    fuzz("decode_move_datagram", 0x5951_0007, |rng| {
        let mut bytes = match rng.below(3) {
            0 => rng.bytes(40),
            1 => honest.to_vec(),
            _ => {
                // A datagram of another kind: the marker byte is not ours.
                let mut bytes = honest.to_vec();
                bytes[0] = rng.byte();
                bytes
            }
        };
        if rng.below(2) == 0 {
            rng.mutate(&mut bytes);
        }
        let _ = decode_move_datagram(&bytes);
    });
}

/// The gate, written out field by field straight from the documented rules:
/// on any bytes a peer sends, `is_valid` must be exactly this conjunction —
/// it either accepts the whole shape or refuses it, never half.
fn assert_gate_matches_the_written_rules(header: &ShardHeader) {
    let lawful = header.stripes >= 1
        && header.stripe < header.stripes
        && header.k >= 1
        && header.m >= 1
        && header.k as usize + header.m as usize <= MAX_TOTAL_SHARDS
        && header.shard_bytes >= 1
        && header.last_bytes >= 1
        && header.last_bytes <= header.shard_bytes as u32;
    assert_eq!(
        header.is_valid(),
        lawful,
        "is_valid disagrees with the documented rules: {header:?}"
    );
}

#[test]
fn shard_header_decode_never_panics() {
    let honest = ShardHeader {
        stripe: 3,
        stripes: 8,
        k: 16,
        m: 4,
        shard_bytes: 1024,
        last_bytes: 700,
    };
    let honest_bytes = honest.encode();
    assert_eq!(ShardHeader::decode(&honest_bytes), honest);
    // Byte-for-byte mutation: every one of the 12 bytes at every one of its
    // 256 values, exhaustively — no single flipped field may pass the gate.
    for at in 0..SHARD_HEADER_LEN {
        for value in 0..=255u8 {
            let mut bytes = honest_bytes;
            bytes[at] = value;
            assert_gate_matches_the_written_rules(&ShardHeader::decode(&bytes));
        }
    }
    fuzz("ShardHeader::decode", 0x5951_0009, |rng| {
        let mut bytes = [0u8; SHARD_HEADER_LEN];
        match rng.below(2) {
            0 => {
                for byte in &mut bytes {
                    *byte = rng.byte();
                }
            }
            _ => {
                bytes = honest_bytes;
                let at = rng.below(SHARD_HEADER_LEN);
                bytes[at] ^= 1 << rng.below(8);
            }
        }
        assert_gate_matches_the_written_rules(&ShardHeader::decode(&bytes));
    });
}

#[test]
fn audio_datagrams_take_any_bytes() {
    let honest = encode_audio_datagram(
        0x0102_0304,
        0x0102_0304_0506_0708,
        &[0xAA; 8],
        Some(&[0xBB; 8]),
    )
    .expect("a test datagram encodes");
    assert_eq!(
        decode_audio_datagram(&honest),
        Some(AudioDatagram {
            seq: 0x0102_0304,
            t_ns: 0x0102_0304_0506_0708,
            payload: vec![0xAA; 8],
            prev: Some(vec![0xBB; 8]),
        })
    );
    fuzz("decode_audio_datagram", 0x5951_0008, |rng| {
        let mut bytes = match rng.below(4) {
            0 => rng.bytes(60),
            1 => honest.to_vec(),
            2 => {
                // A length field that lies: random len/dup_len bytes, the
                // body unchanged — the total must still add up exactly.
                let mut bytes = honest.to_vec();
                bytes[13] = rng.byte();
                bytes[14] = rng.byte();
                bytes
            }
            _ => {
                // A datagram of another kind: the marker byte is not ours.
                let mut bytes = honest.to_vec();
                bytes[0] = rng.byte();
                bytes
            }
        };
        if rng.below(2) == 0 {
            rng.mutate(&mut bytes);
        }
        let _ = decode_audio_datagram(&bytes);
    });
}
