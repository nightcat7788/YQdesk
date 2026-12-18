use yq_core::protocol::*;

#[test]
fn unknown_control_message_is_skipped() {
    // 变体号 99 不存在；长度前缀保证后面的消息仍然对得上。
    let mut frame = 4u32.to_le_bytes().to_vec();
    frame.extend_from_slice(&99u32.to_le_bytes());
    assert!(matches!(
        decode_control(&frame),
        Err(ControlReadError::Unknown)
    ));
}

#[test]
fn control_frame_length_is_bounded() {
    let frame = ((CONTROL_MAX_LEN + 1) as u32).to_le_bytes();
    assert!(matches!(
        decode_control(&frame),
        Err(ControlReadError::TooLarge)
    ));
}

#[test]
fn truncated_control_frame_is_rejected() {
    let msg = ControlMessage::Busy;
    let mut frame = encode_control(&msg).unwrap();
    assert_eq!(decode_control(&frame).unwrap(), msg);
    frame.pop();
    assert!(decode_control(&frame).is_err());
}

#[test]
fn enum_values_are_stable() {
    assert_eq!(StreamKind::Video as u8, 1);
    assert_eq!(StreamKind::Input as u8, 2);
    assert_eq!(StreamKind::Clipboard as u8, 3);
    assert_eq!(
        (Codec::H264 as u8, Codec::Hevc as u8, Codec::Av1 as u8),
        (0, 1, 2)
    );
    assert_eq!(Codec::from_u8(1), Some(Codec::Hevc));
    assert_eq!(Codec::from_u8(9), None);
    // 定长整数下，RejectReason 的变体号是一个 u32
    assert_eq!(encode(&RejectReason::BadToken).unwrap(), vec![0, 0, 0, 0]);
    assert_eq!(encode(&RejectReason::Internal).unwrap(), vec![3, 0, 0, 0]);
    assert_eq!(
        encode(&RejectReason::NoCommonCodec).unwrap(),
        vec![4, 0, 0, 0]
    );
}

#[test]
fn keyframe_flag_round_trips() {
    let mut h = FrameHeader {
        seq: 9,
        capture_ns: 10,
        codec: 0,
        flags: 0,
        display_id: 1,
        width: 2560,
        height: 1440,
        payload_len: 3,
    };
    assert!(!h.is_keyframe());
    h.flags |= FLAG_KEYFRAME;
    assert!(FrameHeader::decode(&h.encode()).unwrap().is_keyframe());
}
