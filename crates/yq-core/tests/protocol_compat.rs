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

/// `wire::decode` 拒绝尾部多余字节（`FrameHeader::decode` 依赖这一点），
/// `decode_control` 对同一情形（长度前缀之外有剩余字节）按文档返回
/// `Closed`。
#[test]
fn trailing_bytes_are_rejected() {
    let mut bytes = encode(&ControlMessage::Busy).unwrap();
    assert!(decode::<CONTROL_MAX_LEN, ControlMessage>(&bytes).is_ok());
    bytes.extend_from_slice(&[0u8; 4]);
    assert!(
        decode::<CONTROL_MAX_LEN, ControlMessage>(&bytes).is_err(),
        "wire::decode must not ignore trailing bytes"
    );
    // decode_control 的文档承诺：body 与长度前缀不符（含多出来的字节）
    // 一律是 Closed。
    let mut frame = encode_control(&ControlMessage::Busy).unwrap();
    frame.extend_from_slice(&[0u8; 4]);
    assert!(matches!(
        decode_control(&frame),
        Err(ControlReadError::Closed)
    ));
}

/// `Hello` 的 Debug 会经由错误消息（如 controller 的 "unexpected handshake
/// reply: {other:?}"）进持久日志：令牌必须以 `<redacted>` 呈现，其余变体
/// 保持派生 Debug 的原样格式。
#[test]
fn hello_debug_redacts_the_token() {
    let hello = ControlMessage::Hello {
        version: PROTOCOL_VERSION,
        token: [3u8; 32],
        capabilities: Capabilities {
            codecs: vec![0],
            max_width: 1920,
            max_height: 1080,
        },
        permission: permission::VIEW,
    };
    let text = format!("{hello:?}");
    assert!(
        text.contains("<redacted>"),
        "the token must be redacted, got: {text}"
    );
    assert!(
        !text.contains("3, 3, 3"),
        "the raw token bytes must not leak: {text}"
    );
    assert!(
        text.contains("Hello {"),
        "the variant name and shape must stay as the derive printed it: {text}"
    );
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
    // 计划 B：流类型的值不变，鼠标键的值从此冻结。
    assert_eq!(StreamKind::Video as u8, 1);
    assert_eq!(StreamKind::Input as u8, 2);
    assert_eq!(StreamKind::Clipboard as u8, 3);
    assert_eq!(MouseButton::X2 as u8, 4);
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
