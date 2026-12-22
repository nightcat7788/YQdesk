//! The audio wire: fixed-layout datagrams and the display list's entry.
//!
//! An audio datagram is explicit bytes, never bincode. Both length bytes
//! must add up to the datagram's real size exactly; a datagram whose lengths
//! lie is dropped without allocating, a datagram over
//! [`AUDIO_DATAGRAM_MAX`] is dropped unread, and a marker that is not
//! [`AUDIO_MARKER`] is a datagram of another kind — dropped, never a
//! connection error.

use yq_core::protocol::{
    AUDIO_CODEC_OPUS, AUDIO_DATAGRAM_MAX, AUDIO_DATAGRAM_MIN, AUDIO_MARKER, AUDIO_MAX_PAYLOAD,
    AudioDatagram, AudioFormat, ControlMessage, DisplayEntry, DisplayInfo, decode_audio_datagram,
    decode_control, encode_audio_datagram, encode_control,
};

#[test]
fn round_trips_payload_and_prev() {
    let frame =
        encode_audio_datagram(0x0102_0304, 0x0102_0304_0506_0708, b"opus", Some(b"prev")).unwrap();
    // 显式布局：[2][seq u32 le][t_ns u64 le][len u8][dup_len u8][payload][dup]。
    assert_eq!(frame.len(), AUDIO_DATAGRAM_MIN + 4 + 4);
    assert_eq!(frame[0], AUDIO_MARKER);
    assert_eq!(&frame[1..5], &0x0102_0304u32.to_le_bytes());
    assert_eq!(frame[13], 4); // len
    assert_eq!(frame[14], 4); // dup_len
    assert_eq!(
        decode_audio_datagram(&frame),
        Some(AudioDatagram {
            seq: 0x0102_0304,
            t_ns: 0x0102_0304_0506_0708,
            payload: b"opus".to_vec(),
            prev: Some(b"prev".to_vec()),
        })
    );
    // 没有上一帧可带：dup_len 为 0，prev 解成 None。
    let frame = encode_audio_datagram(1, 2, b"only", None).unwrap();
    assert_eq!(frame[14], 0);
    assert_eq!(
        decode_audio_datagram(&frame),
        Some(AudioDatagram {
            seq: 1,
            t_ns: 2,
            payload: b"only".to_vec(),
            prev: None,
        })
    );
}

#[test]
fn a_datagram_whose_lengths_lie_is_none() {
    // 8 B 的裸输入就够断言"不按声明长度分配"：长度核对不过，什么都不分配。
    let tiny = [AUDIO_MARKER, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(decode_audio_datagram(&tiny), None);

    let frame = encode_audio_datagram(7, 8, &[9u8; 4], Some(&[1u8; 4])).unwrap();
    // len 字节撒谎：声明的总长与真实字节数不符。
    let mut lying = frame;
    lying[13] = 255;
    assert_eq!(decode_audio_datagram(&lying), None);
    // dup_len 字节撒谎：同理。
    let mut lying = encode_audio_datagram(7, 8, &[9u8; 4], Some(&[1u8; 4])).unwrap();
    lying[14] = 255;
    assert_eq!(decode_audio_datagram(&lying), None);
    // 截断：少一个字节都不行。
    let frame = encode_audio_datagram(7, 8, &[9u8; 4], None).unwrap();
    assert_eq!(decode_audio_datagram(&frame[..frame.len() - 1]), None);
    assert_eq!(
        decode_audio_datagram(&frame[..AUDIO_DATAGRAM_MIN - 1]),
        None
    );
    // 超过 AUDIO_DATAGRAM_MAX：一律 None。
    let mut over = vec![0u8; AUDIO_DATAGRAM_MAX + 1];
    over[0] = AUDIO_MARKER;
    assert_eq!(decode_audio_datagram(&over), None);
}

#[test]
fn wrong_marker_is_none() {
    let mut frame = encode_audio_datagram(1, 2, b"x", None).unwrap();
    // 1 是 MOVE_MARKER：别的种类，丢弃，绝不是连接错误。
    frame[0] = 1;
    assert_eq!(decode_audio_datagram(&frame), None);
    assert_eq!(decode_audio_datagram(&[3u8; AUDIO_DATAGRAM_MIN]), None);
}

#[test]
fn maximal_payloads_still_encode_within_525_bytes() {
    let frame = encode_audio_datagram(
        9,
        10,
        &[0xA5u8; AUDIO_MAX_PAYLOAD],
        Some(&[0x5Au8; AUDIO_MAX_PAYLOAD]),
    )
    .unwrap();
    assert_eq!(frame.len(), AUDIO_DATAGRAM_MAX); // 15 + 255 + 255 = 525
    let got = decode_audio_datagram(&frame).unwrap();
    assert_eq!(got.payload.len(), AUDIO_MAX_PAYLOAD);
    assert_eq!(
        got.prev.as_deref().map(<[u8]>::len),
        Some(AUDIO_MAX_PAYLOAD)
    );
}

#[test]
fn audio_format_counts_samples_per_frame() {
    let format = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
        frame_ms: 20,
        codec: AUDIO_CODEC_OPUS,
    };
    // 48000 * 20 / 1000 = 960，与声道数无关。
    assert_eq!(format.samples_per_frame(), 960);
    assert_eq!(AUDIO_CODEC_OPUS, 0);
}

#[test]
fn display_names_are_cut_on_the_encoding_side() {
    let entry = DisplayEntry::new(
        DisplayInfo {
            display_id: 0,
            width: 3072,
            height: 1920,
        },
        "显示器".repeat(30),
        0,
        0,
        60_000,
        1500,
    );
    // 编码端截到 ≤ 32 字符；解码端由 CONTROL_MAX_LEN 的 bincode 上界兜底。
    assert_eq!(entry.name.chars().count(), 32);
    let msg = ControlMessage::DisplayList {
        displays: vec![entry],
    };
    let frame = encode_control(&msg).unwrap();
    assert_eq!(decode_control(&frame).unwrap(), msg);
}
