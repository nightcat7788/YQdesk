//! The file-transfer parsers, fed random and mutated input from a fixed
//! seed: the chunk frame and the file control messages (through their two
//! richest variants) must not panic, hang or allocate by an attacker's
//! say-so.
//!
//! The same skeleton as `parse_fuzz.rs`: pure random bytes, honest inputs,
//! and honest inputs carrying one of the four mutations (a flipped bit, a
//! truncation, trailing bytes, a length prefix that lies in either
//! direction). The probes are synchronous functions, so there is no outer
//! `tokio::time::timeout`; a hang shows up as the gate's timeout.

use std::time::Instant;

/// The fixed transfer_id the honest inputs use; arbitrary but frozen.
const TRANSFER_ID: TransferId = [
    0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
];

use yq_core::protocol::{
    CONTROL_MAX_LEN, ControlMessage, FILE_CHUNK_HEADER_LEN, FILE_CHUNK_LEN, FILE_STREAMS,
    FileEntry, FileListing, TransferId, decode, decode_chunk_header, decode_control, encode,
    encode_control,
};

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

/// One input to hand a parser: pure random bytes, an honest one, or an
/// honest one with trailing bytes — and half the time mutated.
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
fn chunk_headers_take_any_12_bytes() {
    fuzz("decode_chunk_header", 0x5951_0008, |rng| {
        let mut bytes = [0u8; FILE_CHUNK_HEADER_LEN];
        for byte in &mut bytes {
            *byte = rng.byte();
        }
        let _ = decode_chunk_header(&bytes);
    });
}

#[test]
fn file_control_messages_take_broken_and_lying_input() {
    // The two richest file messages: a nested struct with a fixed-size hash,
    // and a listing with a Vec of entries. Their honest bodies parse, and
    // the honest length-prefixed frames (fed to the body decoder by mistake)
    // must still fail gracefully, not panic.
    let offer = ControlMessage::FileOffer {
        transfer_id: TRANSFER_ID,
        name: "报告.docx".into(),
        size: 0x0102_0304_0506_0708,
        sha256: [0xA5; 32],
        chunk_len: FILE_CHUNK_LEN,
        streams: FILE_STREAMS,
    };
    let listing = ControlMessage::FileListing(FileListing {
        path: "文档".into(),
        error: String::new(),
        truncated: false,
        entries: vec![
            FileEntry {
                name: "报告.docx".into(),
                is_dir: false,
                size: 0x0102_0304_0506_0708,
                modified_ms: 0x1122_3344_5566_7788,
            },
            FileEntry {
                name: "照片".into(),
                is_dir: true,
                size: 0,
                modified_ms: 0,
            },
        ],
    });
    let honest: Vec<Vec<u8>> = vec![
        encode(&offer).expect("a test message encodes"),
        encode(&listing).expect("a test message encodes"),
        encode_control(&offer).expect("a test message encodes"),
        encode_control(&listing).expect("a test message encodes"),
    ];
    fuzz("wire::decode::<ControlMessage> file", 0x5951_0009, |rng| {
        let bytes = mixed_frame(rng, &honest);
        let _ = decode::<CONTROL_MAX_LEN, ControlMessage>(&bytes);
    });
    fuzz("decode_control file frames", 0x5951_000A, |rng| {
        let frames = [
            encode_control(&offer).expect("a test message encodes"),
            encode_control(&listing).expect("a test message encodes"),
        ];
        let frame = mixed_frame(rng, &frames);
        let _ = decode_control(&frame);
    });
}
