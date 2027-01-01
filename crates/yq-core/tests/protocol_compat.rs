use serde::Deserialize;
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

/// 旧构建认识的 `ControlMessage`：恰为前11个变体。本地照抄一份，为的是让
/// 下面的证明跑在真正的线上字节上——旧对端收到新构建的 `Features` 帧时，
/// 解码就是在这里失败的（变体号越界，根本走不到任何字段，所以字段全是
/// 死代码）。
#[derive(Deserialize)]
#[allow(dead_code)]
enum PrefixOnlyControl {
    Hello {
        version: u16,
        token: [u8; 32],
        capabilities: Capabilities,
        permission: u8,
    },
    Welcome {
        version: u16,
        display: DisplayInfo,
        codec: u8,
        width: u16,
        height: u16,
        granted: u8,
    },
    Busy,
    Reject {
        reason: RejectReason,
    },
    Ping {
        t1: u64,
    },
    Pong {
        t1: u64,
        t2: u64,
        t3: u64,
    },
    KeyframeRequest {
        after_seq: u64,
    },
    ReceiverReport(ReceiverReport),
    SenderStats(SenderStats),
    Authorizing,
    SetClipboardSync {
        enabled: bool,
    },
}

/// 旧构建的 `decode_control`：除枚举类型外与 `protocol::control` 里的实现
/// 逐字相同——失败即 `Unknown`，读方跳过这一帧继续读。
fn prefix_decode_control(frame: &[u8]) -> Result<PrefixOnlyControl, ControlReadError> {
    let Some((len_bytes, body)) = frame.split_first_chunk::<4>() else {
        return Err(ControlReadError::Closed);
    };
    let len = u32::from_le_bytes(*len_bytes) as usize;
    if len > CONTROL_MAX_LEN {
        return Err(ControlReadError::TooLarge);
    }
    if body.len() != len {
        return Err(ControlReadError::Closed);
    }
    decode::<CONTROL_MAX_LEN, PrefixOnlyControl>(body).map_err(|_| ControlReadError::Unknown)
}

/// 只认识前 11 个变体的解码器把 `Features` 按 `Unknown` 跳过：变体号 11
/// 钉死在这里（永远不许移动），真正的线上字节在旧解码器下解不开，而新
/// 构建自己能解回来。
#[test]
fn a_decoder_that_knows_only_the_prefix_skips_features_as_unknown() {
    let frame = encode_control(&ControlMessage::Features { flags: u64::MAX }).unwrap();
    // 第 12 个变体：线上变体号 11。
    assert_eq!(&frame[4..8], &11u32.to_le_bytes());
    assert!(
        matches!(
            prefix_decode_control(&frame),
            Err(ControlReadError::Unknown)
        ),
        "a prefix-only decoder must report Unknown for a Features frame"
    );
    // 新构建自己照常解回。
    assert_eq!(
        decode_control(&frame).unwrap(),
        ControlMessage::Features { flags: u64::MAX }
    );
}

/// 计划 2C 的七个变体同样排在末尾：只认识前 11 个变体的旧解码器把它们全部
/// 按 `Unknown` 跳过，而新构建自己照常解回。第一个 2C 变体的线上序号 12
/// 钉死在这里（永远不许移动）。
#[test]
fn a_decoder_that_knows_only_the_prefix_skips_the_audio_and_display_variants_as_unknown() {
    let messages = [
        ControlMessage::DisplayList {
            displays: vec![DisplayEntry {
                info: DisplayInfo {
                    display_id: 1,
                    width: 1920,
                    height: 1080,
                },
                name: "Display 1".into(),
                x: 0,
                y: 0,
                refresh_mhz: 60_000,
                scale_permille: 1500,
            }],
        },
        ControlMessage::SelectDisplay { display_id: 1 },
        ControlMessage::DisplaySwitched {
            display_id: 1,
            width: 1920,
            height: 1080,
        },
        ControlMessage::AudioRequest { on: true },
        ControlMessage::AudioStarted {
            format: AudioFormat {
                sample_rate: 48_000,
                channels: 2,
                frame_ms: 20,
                codec: AUDIO_CODEC_OPUS,
            },
        },
        ControlMessage::AudioRefused {
            reason: "audio capture unavailable".into(),
        },
        ControlMessage::SetSpeakerMute {
            muted: true,
            restore_on_end: true,
        },
    ];
    for (n, message) in messages.iter().enumerate() {
        let frame = encode_control(message).unwrap();
        if n == 0 {
            // 第 13 个变体：线上变体号 12。
            assert_eq!(&frame[4..8], &12u32.to_le_bytes());
        }
        assert!(
            matches!(
                prefix_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "a prefix-only decoder must report Unknown for a {message:?} frame"
        );
        // 新构建自己照常解回（七个新变体 encode_control → decode_control 往返）。
        assert_eq!(decode_control(&frame).unwrap(), *message);
    }
}

/// 2B 追加的十个文件变体：只认识前 11 个变体的旧解码器照旧把它们按
/// `Unknown` 跳过——机制与 `Features` 那条相同。十个变体号（19–28）在此
/// 逐个钉死：永远追加在末尾、不许重排；真正的线上字节在旧解码器下解不
/// 开，而新构建自己能解回来。
#[test]
fn a_decoder_that_knows_only_the_prefix_skips_the_file_variants_as_unknown() {
    let transfer_id = [0x11u8; 16];
    let messages = [
        ControlMessage::FileOffer {
            transfer_id,
            name: "a.txt".into(),
            size: 3,
            sha256: [0; 32],
            chunk_len: 64 * 1024,
            streams: 4,
        },
        ControlMessage::FileAnswer {
            transfer_id,
            accepted: false,
            resume_offset: 0,
            reason: Some(FileReject::Busy),
        },
        ControlMessage::FileCancel { transfer_id },
        ControlMessage::FileDone { transfer_id },
        ControlMessage::FileError {
            transfer_id,
            reason: FileReject::IoFailed,
        },
        ControlMessage::FileBrowse {
            request_id: 1,
            path: String::new(),
        },
        ControlMessage::FileListing(FileListing {
            path: String::new(),
            error: String::new(),
            truncated: false,
            entries: Vec::new(),
        }),
        ControlMessage::FileMkdir {
            request_id: 2,
            path: String::new(),
        },
        ControlMessage::FilePull {
            request_id: 3,
            path: String::new(),
        },
        ControlMessage::FileOpResult {
            request_id: 4,
            error: String::new(),
        },
    ];
    for (i, message) in messages.iter().enumerate() {
        let frame = encode_control(message).unwrap();
        // 第 20–29 个变体：线上变体号 19–28，紧跟在计划 2C 的七个（12–18）之后。
        assert_eq!(&frame[4..8], &((i + 19) as u32).to_le_bytes());
        assert!(
            matches!(
                prefix_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "a prefix-only decoder must report Unknown for file variant {i}"
        );
        // 新构建自己照常解回。
        assert_eq!(decode_control(&frame).unwrap(), *message);
    }
}

/// 只认识前 11 个变体的解码器同样把本计划追加的两个变体按 `Unknown` 跳过：
/// 线上变体号 29 与 30 钉死在这里（永远不许移动——计划 2C 的七个与计划 2B
/// 的十个先于本计划合入，把这两个变体从 12、13 推到了 29、30；没有任何发布
/// 过的构建带过 12、13），真正的线上字节在旧解码器下解不开，而新构建自己能
/// 解回来。
#[test]
fn a_decoder_that_knows_only_the_prefix_skips_the_password_frames_as_unknown() {
    let challenge = ControlMessage::PasswordChallenge {
        salt: [1; 16],
        nonce: [2; 32],
    };
    let proof = ControlMessage::PasswordProof {
        client_nonce: [3; 16],
        proof: [4; 32],
    };
    let challenge_frame = encode_control(&challenge).unwrap();
    let proof_frame = encode_control(&proof).unwrap();
    // 第 30、31 个变体：线上变体号 29 与 30，紧跟在计划 2B 的十个（19–28）之后。
    assert_eq!(&challenge_frame[4..8], &29u32.to_le_bytes());
    assert_eq!(&proof_frame[4..8], &30u32.to_le_bytes());
    assert!(
        matches!(
            prefix_decode_control(&challenge_frame),
            Err(ControlReadError::Unknown)
        ),
        "a prefix-only decoder must report Unknown for a PasswordChallenge frame"
    );
    assert!(
        matches!(
            prefix_decode_control(&proof_frame),
            Err(ControlReadError::Unknown)
        ),
        "a prefix-only decoder must report Unknown for a PasswordProof frame"
    );
    // 新构建自己照常解回。
    assert_eq!(decode_control(&challenge_frame).unwrap(), challenge);
    assert_eq!(decode_control(&proof_frame).unwrap(), proof);
}

/// “3A 之前的完整构建”认识的 `ControlMessage`：恰为计划 3A 之前的 31 个变
/// 体（前 11 个 + 计划 2C 的七个 + 计划 2B 的十个 + 计划 2A 的两个）。与上面的
/// `PrefixOnlyControl` 一样是本地照抄（字段逐字相同；变体号 31 越界，解码走
/// 不到任何字段）。两个枚举并存，而不是把前一个“扩到末尾”：上面几条证明
/// 要的正是只认识前 11 个变体的解码器，扩了它们就不成立。
#[derive(Deserialize)]
#[allow(dead_code)]
enum PreStreamReportControl {
    Hello {
        version: u16,
        token: [u8; 32],
        capabilities: Capabilities,
        permission: u8,
    },
    Welcome {
        version: u16,
        display: DisplayInfo,
        codec: u8,
        width: u16,
        height: u16,
        granted: u8,
    },
    Busy,
    Reject {
        reason: RejectReason,
    },
    Ping {
        t1: u64,
    },
    Pong {
        t1: u64,
        t2: u64,
        t3: u64,
    },
    KeyframeRequest {
        after_seq: u64,
    },
    ReceiverReport(ReceiverReport),
    SenderStats(SenderStats),
    Authorizing,
    SetClipboardSync {
        enabled: bool,
    },
    Features {
        flags: u64,
    },
    DisplayList {
        displays: Vec<DisplayEntry>,
    },
    SelectDisplay {
        display_id: u8,
    },
    DisplaySwitched {
        display_id: u8,
        width: u16,
        height: u16,
    },
    AudioRequest {
        on: bool,
    },
    AudioStarted {
        format: AudioFormat,
    },
    AudioRefused {
        reason: String,
    },
    SetSpeakerMute {
        muted: bool,
        restore_on_end: bool,
    },
    FileOffer {
        transfer_id: TransferId,
        name: String,
        size: u64,
        sha256: [u8; 32],
        chunk_len: u32,
        streams: u8,
    },
    FileAnswer {
        transfer_id: TransferId,
        accepted: bool,
        resume_offset: u64,
        reason: Option<FileReject>,
    },
    FileCancel {
        transfer_id: TransferId,
    },
    FileDone {
        transfer_id: TransferId,
    },
    FileError {
        transfer_id: TransferId,
        reason: FileReject,
    },
    FileBrowse {
        request_id: u32,
        path: String,
    },
    FileListing(FileListing),
    FileMkdir {
        request_id: u32,
        path: String,
    },
    FilePull {
        request_id: u32,
        path: String,
    },
    FileOpResult {
        request_id: u32,
        error: String,
    },
    PasswordChallenge {
        salt: [u8; 16],
        nonce: [u8; 32],
    },
    PasswordProof {
        client_nonce: [u8; 16],
        proof: [u8; 32],
    },
}

/// 3A 之前的完整构建的 `decode_control`：除枚举类型外与 `prefix_decode_control`
/// 逐字相同——失败即 `Unknown`，读方跳过这一帧继续读。
fn pre_stream_report_decode_control(
    frame: &[u8],
) -> Result<PreStreamReportControl, ControlReadError> {
    let Some((len_bytes, body)) = frame.split_first_chunk::<4>() else {
        return Err(ControlReadError::Closed);
    };
    let len = u32::from_le_bytes(*len_bytes) as usize;
    if len > CONTROL_MAX_LEN {
        return Err(ControlReadError::TooLarge);
    }
    if body.len() != len {
        return Err(ControlReadError::Closed);
    }
    decode::<CONTROL_MAX_LEN, PreStreamReportControl>(body).map_err(|_| ControlReadError::Unknown)
}

/// 计划 3A Task 2：`StreamReport` 的往返——六个字段都取非零值（0 会掩盖字
/// 段错位）。线上序号紧接在计划 2A 的 `PasswordProof`（30）之后，即 31。
#[test]
fn a_stream_report_round_trips() {
    let message = ControlMessage::StreamReport(StreamReport {
        completed_bytes: 1_234_567,
        late_holed: 3,
        late_starved: 11,
        last_keyframe_seq: 900,
        fec_recovered: 5,
        parity_bytes: 4096,
    });
    let frame = encode_control(&message).unwrap();
    // 第 32 个变体：线上序号 31（前 11 个 + 2C 七个 + 2B 十个 + 2A 两个之后）。
    assert_eq!(&frame[4..8], &31u32.to_le_bytes());
    assert_eq!(decode_control(&frame).unwrap(), message);
}

/// “认识除 `StreamReport` 外全部变体”的解码器（3A 之前的完整构建，31 个变
/// 体）把 `StreamReport` 按 `Unknown` 跳过：真正的线上字节在它之下解不开，
/// 而新构建自己能解回。对照：同一个解码器认得 3A 之前的最后一个变体
/// `PasswordProof`（30）——它不是“什么都不认”的解码器。
#[test]
fn a_decoder_that_knows_everything_but_the_stream_report_skips_it() {
    let message = ControlMessage::StreamReport(StreamReport {
        completed_bytes: 7,
        late_holed: 1,
        late_starved: 2,
        last_keyframe_seq: 9,
        fec_recovered: 0,
        parity_bytes: 0,
    });
    let frame = encode_control(&message).unwrap();
    assert!(
        matches!(
            pre_stream_report_decode_control(&frame),
            Err(ControlReadError::Unknown)
        ),
        "a decoder from before plan 3A must report Unknown for a StreamReport frame"
    );
    // 新构建自己照常解回。
    assert_eq!(decode_control(&frame).unwrap(), message);

    // 对照：3A 之前的最后一个变体，同一个解码器照常认得。
    let last_before = ControlMessage::PasswordProof {
        client_nonce: [3; 16],
        proof: [4; 32],
    };
    let frame = encode_control(&last_before).unwrap();
    assert_eq!(&frame[4..8], &30u32.to_le_bytes());
    assert!(
        matches!(
            pre_stream_report_decode_control(&frame),
            Ok(PreStreamReportControl::PasswordProof { .. })
        ),
        "a decoder from before plan 3A must still know PasswordProof, the last variant before it"
    );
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
    // 计划 2B：文件流的值冻结。音频不占种类号（它不带 kind 字节），所以 5 是
    // 文件流之后的第一个空号。
    assert_eq!(StreamKind::File as u8, 4);
    // 计划 3B：视频分片流占 5。
    assert_eq!(StreamKind::VideoShard as u8, 5);
    // 端口转发流占 6；YUV 4:4:4 编解码器占 3。
    assert_eq!(StreamKind::PortForward as u8, 6);
    assert_eq!(Codec::Yuv444 as u8, 3);
    assert_eq!(Codec::from_u8(3), Some(Codec::Yuv444));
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

/// 计划 3A Task 8：`write_control` 改走 warn 兜底后，穷举匹配保证每个
/// `ControlMessage` 变体都能编码且落在 `CONTROL_MAX_LEN` 内——新增变体不补
/// 臂就编译不过。
#[test]
fn every_control_message_variant_encodes_within_the_bound() {
    fn encode_by_match(msg: &ControlMessage) -> Result<Vec<u8>, WireError> {
        match msg {
            ControlMessage::Hello { .. }
            | ControlMessage::Welcome { .. }
            | ControlMessage::Busy
            | ControlMessage::Reject { .. }
            | ControlMessage::Ping { .. }
            | ControlMessage::Pong { .. }
            | ControlMessage::KeyframeRequest { .. }
            | ControlMessage::ReceiverReport(_)
            | ControlMessage::SenderStats(_)
            | ControlMessage::Authorizing
            | ControlMessage::SetClipboardSync { .. }
            | ControlMessage::Features { .. }
            | ControlMessage::DisplayList { .. }
            | ControlMessage::SelectDisplay { .. }
            | ControlMessage::DisplaySwitched { .. }
            | ControlMessage::AudioRequest { .. }
            | ControlMessage::AudioStarted { .. }
            | ControlMessage::AudioRefused { .. }
            | ControlMessage::SetSpeakerMute { .. }
            | ControlMessage::FileOffer { .. }
            | ControlMessage::FileAnswer { .. }
            | ControlMessage::FileCancel { .. }
            | ControlMessage::FileDone { .. }
            | ControlMessage::FileError { .. }
            | ControlMessage::FileBrowse { .. }
            | ControlMessage::FileListing(_)
            | ControlMessage::FileMkdir { .. }
            | ControlMessage::FilePull { .. }
            | ControlMessage::FileOpResult { .. }
            | ControlMessage::PasswordChallenge { .. }
            | ControlMessage::PasswordProof { .. }
            | ControlMessage::StreamReport(_)
            | ControlMessage::SetQualityTier { .. }
            | ControlMessage::QualityTierApplied { .. }
            | ControlMessage::SetPrivacyMode { .. }
            | ControlMessage::PrivacyModeState { .. }
            | ControlMessage::SetVideoPaused { .. }
            | ControlMessage::TerminalOpen { .. }
            | ControlMessage::TerminalOpened { .. }
            | ControlMessage::TerminalRefused { .. }
            | ControlMessage::TerminalData { .. }
            | ControlMessage::TerminalResize { .. }
            | ControlMessage::TerminalClose { .. }
            | ControlMessage::TerminalExited { .. }
            | ControlMessage::WolRelayRequest { .. }
            | ControlMessage::WolRelayResult { .. }
            | ControlMessage::SetColorMode { .. }
            | ControlMessage::ColorModeApplied { .. }
            | ControlMessage::SetTargetFps { .. }
            | ControlMessage::TargetFpsApplied { .. }
            | ControlMessage::SetGamepadEnabled { .. }
            | ControlMessage::GamepadBackendState { .. }
            | ControlMessage::ClipboardStageFiles { .. }
            | ControlMessage::ClipboardFilesMounted { .. }
            | ControlMessage::CursorState { .. }
            | ControlMessage::SystemHealth { .. }
            | ControlMessage::SetVirtualDisplay { .. }
            | ControlMessage::VirtualDisplayState { .. }
            | ControlMessage::AgentRequest { .. }
            | ControlMessage::AgentResponseChunk { .. }
            | ControlMessage::FileSetPaused { .. }
            | ControlMessage::FileUltraOffer { .. }
            | ControlMessage::FileSegmentVerify { .. }
            | ControlMessage::FileTreeOffer { .. }
            | ControlMessage::FileTreeNeedBatch { .. }
            | ControlMessage::ClipboardPullResumable { .. }
            | ControlMessage::WebRtcSignal { .. }
            | ControlMessage::ResizeVirtualDisplay { .. }
            | ControlMessage::VirtualDisplayResized { .. }
            | ControlMessage::InputApplied { .. }
            | ControlMessage::PowerRequest { .. }
            | ControlMessage::PowerResult { .. }
            | ControlMessage::FirstInputApplied => encode_control(msg),
        }
    }
    let receipt = encode_by_match(&ControlMessage::FirstInputApplied).unwrap();
    assert!(matches!(
        prefix_decode_control(&receipt),
        Err(ControlReadError::Unknown)
    ));
    assert_eq!(
        decode_control(&receipt).unwrap(),
        ControlMessage::FirstInputApplied
    );
    let samples = [
        ControlMessage::FirstInputApplied,
        ControlMessage::Hello {
            version: PROTOCOL_VERSION,
            token: [1; 32],
            capabilities: Capabilities {
                codecs: vec![0],
                max_width: 3840,
                max_height: 2160,
            },
            permission: permission::CONTROL,
        },
        ControlMessage::Welcome {
            version: PROTOCOL_VERSION,
            display: DisplayInfo {
                display_id: 0,
                width: 1920,
                height: 1080,
            },
            codec: 0,
            width: 1920,
            height: 1080,
            granted: permission::CONTROL,
        },
        ControlMessage::Busy,
        ControlMessage::Reject {
            reason: RejectReason::BadToken,
        },
        ControlMessage::Ping { t1: 1 },
        ControlMessage::Pong {
            t1: 1,
            t2: 2,
            t3: 3,
        },
        ControlMessage::KeyframeRequest { after_seq: 4 },
        ControlMessage::ReceiverReport(ReceiverReport::default()),
        ControlMessage::SenderStats(SenderStats {
            target_bitrate_kbps: 8000,
            encode_us_p50: 1000,
            queue_us_p50: 500,
            sent_fps: 60.0,
            dropped_unsent: 0,
            uni_open_waits: 0,
        }),
        ControlMessage::Authorizing,
        ControlMessage::SetClipboardSync { enabled: true },
        ControlMessage::Features { flags: 0 },
        ControlMessage::DisplayList { displays: vec![] },
        ControlMessage::SelectDisplay { display_id: 0 },
        ControlMessage::DisplaySwitched {
            display_id: 0,
            width: 1920,
            height: 1080,
        },
        ControlMessage::AudioRequest { on: true },
        ControlMessage::AudioStarted {
            format: AudioFormat {
                codec: AUDIO_CODEC_OPUS,
                sample_rate: 48_000,
                channels: 2,
                frame_ms: 20,
            },
        },
        ControlMessage::AudioRefused {
            reason: "off".into(),
        },
        ControlMessage::SetSpeakerMute {
            muted: true,
            restore_on_end: true,
        },
        ControlMessage::FileOffer {
            transfer_id: [1; 16],
            name: "a.bin".into(),
            size: 10,
            sha256: [2; 32],
            chunk_len: FILE_CHUNK_LEN,
            streams: FILE_STREAMS,
        },
        ControlMessage::FileAnswer {
            transfer_id: [1; 16],
            accepted: true,
            resume_offset: 0,
            reason: None,
        },
        ControlMessage::FileCancel {
            transfer_id: [1; 16],
        },
        ControlMessage::FileDone {
            transfer_id: [1; 16],
        },
        ControlMessage::FileError {
            transfer_id: [1; 16],
            reason: FileReject::IoFailed,
        },
        ControlMessage::FileBrowse {
            request_id: 1,
            path: String::new(),
        },
        ControlMessage::FileListing(FileListing {
            path: String::new(),
            entries: vec![],
            truncated: false,
            error: String::new(),
        }),
        ControlMessage::FileMkdir {
            request_id: 1,
            path: "dir".into(),
        },
        ControlMessage::FilePull {
            request_id: 1,
            path: "a".into(),
        },
        ControlMessage::FileOpResult {
            request_id: 1,
            error: String::new(),
        },
        ControlMessage::PasswordChallenge {
            salt: [1; 16],
            nonce: [2; 32],
        },
        ControlMessage::PasswordProof {
            client_nonce: [3; 16],
            proof: [4; 32],
        },
        ControlMessage::StreamReport(StreamReport::default()),
        ControlMessage::SetQualityTier {
            tier: QualityTier::Original,
        },
        ControlMessage::QualityTierApplied {
            tier: QualityTier::Smooth,
            target_bitrate_kbps: 4_000,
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
            data: b"echo hello\n".to_vec(),
        },
        ControlMessage::TerminalResize {
            term_id: 1,
            cols: 100,
            rows: 40,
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
            message: "已发送魔术包".into(),
        },
        ControlMessage::SetColorMode {
            mode: ColorMode::Yuv444,
        },
        ControlMessage::ColorModeApplied {
            mode: ColorMode::Yuv444,
            reason: String::new(),
        },
        ControlMessage::SetTargetFps { fps: 144 },
        ControlMessage::TargetFpsApplied { fps: 144 },
        ControlMessage::SetGamepadEnabled { enabled: true },
        ControlMessage::GamepadBackendState {
            enabled: true,
            backend: "vigem".into(),
            reason: String::new(),
        },
        ControlMessage::ClipboardStageFiles {
            batch_id: 7,
            transfer_ids: vec![[0xAA; 16]],
        },
        ControlMessage::ClipboardFilesMounted {
            batch_id: 7,
            ok: true,
            message: String::new(),
        },
        ControlMessage::CursorState {
            shape: CursorShape::Pointer,
            locked: true,
        },
        ControlMessage::SystemHealth {
            summary: "16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天".into(),
        },
        ControlMessage::SetVirtualDisplay {
            mode: VirtualDisplayMode::MatchClient,
            width: 1920,
            height: 1200,
            refresh_hz: 60,
        },
        ControlMessage::VirtualDisplayState {
            mode: VirtualDisplayMode::ExtendSecond,
            driver_ready: true,
            active_display_id: 1,
            width: 2560,
            height: 1440,
            message: "已开启无线扩展副屏".into(),
        },
        ControlMessage::AgentRequest {
            request_id: 1,
            op: AgentOp::ListWindows {
                filter: Some("notepad".into()),
            },
        },
        ControlMessage::AgentResponseChunk {
            request_id: 1,
            ok: true,
            offset: 0,
            total_len: 4,
            eof: true,
            payload: vec![1, 2, 3, 4],
        },
    ];
    for msg in &samples {
        let frame = encode_by_match(msg).expect("every ControlMessage variant must encode");
        assert!(
            frame.len() - 4 <= CONTROL_MAX_LEN,
            "control frame exceeds CONTROL_MAX_LEN: {msg:?}"
        );
    }
}

#[test]
fn frame_header_encode_round_trips_extreme_values() {
    let h = FrameHeader {
        seq: u64::MAX,
        capture_ns: u64::MAX,
        codec: u8::MAX,
        flags: u8::MAX,
        display_id: u8::MAX,
        width: u16::MAX,
        height: u16::MAX,
        payload_len: u32::MAX,
    };
    let encoded = h.encode();
    assert_eq!(FrameHeader::decode(&encoded).unwrap(), h);
}

#[test]
fn quality_tier_and_privacy_variants_append_after_stream_report_and_round_trip() {
    assert_eq!(FEATURE_QUALITY_TIER, 1 << 4);
    assert_eq!(FEATURE_PRIVACY_MODE, 1 << 5);
    assert_ne!(our_features() & FEATURE_QUALITY_TIER, 0);
    assert_ne!(our_features() & FEATURE_PRIVACY_MODE, 0);

    // QualityTier variant indices are frozen: Smooth = 0, Hd = 1, Original = 2.
    assert_eq!(encode(&QualityTier::Smooth).unwrap(), vec![0, 0, 0, 0]);
    assert_eq!(encode(&QualityTier::Hd).unwrap(), vec![1, 0, 0, 0]);
    assert_eq!(encode(&QualityTier::Original).unwrap(), vec![2, 0, 0, 0]);
    assert_eq!(QualityTier::default(), QualityTier::Hd);

    let messages = [
        ControlMessage::SetQualityTier {
            tier: QualityTier::Smooth,
        },
        ControlMessage::QualityTierApplied {
            tier: QualityTier::Original,
            target_bitrate_kbps: 24_000,
        },
        ControlMessage::SetPrivacyMode { enabled: true },
        ControlMessage::PrivacyModeState {
            enabled: false,
            reason: "被控端按 Ctrl+Alt+P 退出了隐私屏".into(),
        },
    ];
    for (idx, message) in messages.iter().enumerate() {
        let frame = encode_control(message).unwrap();
        // Strictly after StreamReport (variant 31): wire indices 32..=35.
        assert_eq!(&frame[4..8], &((32 + idx) as u32).to_le_bytes());
        assert!(
            matches!(
                prefix_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "prefix-only decoder must skip variant {}",
            32 + idx
        );
        assert!(
            matches!(
                pre_stream_report_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "pre-3A decoder must skip variant {}",
            32 + idx
        );
        assert_eq!(decode_control(&frame).unwrap(), *message);
    }
}

#[test]
fn terminal_and_wol_variants_append_after_privacy_mode_and_round_trip() {
    assert_eq!(FEATURE_TERMINAL, 1 << 6);
    assert_eq!(FEATURE_WOL_RELAY, 1 << 7);
    assert_ne!(our_features() & FEATURE_TERMINAL, 0);
    assert_ne!(our_features() & FEATURE_WOL_RELAY, 0);

    let messages = [
        ControlMessage::SetVideoPaused { paused: true },
        ControlMessage::TerminalOpen {
            term_id: 7,
            cols: 120,
            rows: 32,
        },
        ControlMessage::TerminalOpened {
            term_id: 7,
            shell: "powershell".into(),
        },
        ControlMessage::TerminalRefused {
            term_id: 7,
            reason: "被控端已在安全设置中关闭远程终端权限".into(),
        },
        ControlMessage::TerminalData {
            term_id: 7,
            data: "你好 terminal\r\n".as_bytes().to_vec(),
        },
        ControlMessage::TerminalResize {
            term_id: 7,
            cols: 132,
            rows: 40,
        },
        ControlMessage::TerminalClose { term_id: 7 },
        ControlMessage::TerminalExited {
            term_id: 7,
            exit_code: 0,
        },
        ControlMessage::WolRelayRequest {
            mac: [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC],
            broadcast: "192.168.1.255".into(),
        },
        ControlMessage::WolRelayResult {
            ok: true,
            message: "已向 12:34:56:78:9A:BC 发送 WOL 魔术包".into(),
        },
    ];
    for (idx, message) in messages.iter().enumerate() {
        let frame = encode_control(message).unwrap();
        // Strictly after PrivacyModeState (variant 35): wire indices 36..=45.
        assert_eq!(&frame[4..8], &((36 + idx) as u32).to_le_bytes());
        assert!(
            matches!(
                prefix_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "prefix-only decoder must skip variant {}",
            36 + idx
        );
        assert!(
            matches!(
                pre_stream_report_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "pre-3A decoder must skip variant {}",
            36 + idx
        );
        assert_eq!(decode_control(&frame).unwrap(), *message);
    }
}

#[test]
fn true_color_fps_and_gamepad_variants_append_after_wol_and_round_trip() {
    assert_eq!(FEATURE_GAMEPAD, 1 << 8);
    assert_eq!(FEATURE_PORT_FORWARD, 1 << 9);
    assert_eq!(FEATURE_TRUE_COLOR_444, 1 << 10);
    assert_eq!(FEATURE_HIGH_FPS, 1 << 11);
    assert_ne!(our_features() & FEATURE_GAMEPAD, 0);
    assert_ne!(our_features() & FEATURE_PORT_FORWARD, 0);
    assert_ne!(our_features() & FEATURE_TRUE_COLOR_444, 0);
    assert_ne!(our_features() & FEATURE_HIGH_FPS, 0);

    assert_eq!(ColorMode::default(), ColorMode::Yuv420);
    assert_eq!(ColorMode::Yuv420.as_str(), "yuv420");
    assert_eq!(ColorMode::Yuv444.as_str(), "yuv444");
    assert_eq!(ColorMode::from_name("yuv420"), Some(ColorMode::Yuv420));
    assert_eq!(ColorMode::from_name("yuv444"), Some(ColorMode::Yuv444));
    assert_eq!(ColorMode::from_name("other"), None);

    let messages = [
        ControlMessage::SetColorMode {
            mode: ColorMode::Yuv444,
        },
        ControlMessage::ColorModeApplied {
            mode: ColorMode::Yuv444,
            reason: String::new(),
        },
        ControlMessage::SetTargetFps { fps: 144 },
        ControlMessage::TargetFpsApplied { fps: 144 },
        ControlMessage::SetGamepadEnabled { enabled: true },
        ControlMessage::GamepadBackendState {
            enabled: true,
            backend: "vigem".into(),
            reason: String::new(),
        },
        ControlMessage::ClipboardStageFiles {
            batch_id: 7,
            transfer_ids: vec![[0xAA; 16]],
        },
        ControlMessage::ClipboardFilesMounted {
            batch_id: 7,
            ok: true,
            message: String::new(),
        },
    ];
    for (idx, message) in messages.iter().enumerate() {
        let frame = encode_control(message).unwrap();
        // Strictly after WolRelayResult (variant 45): wire indices 46..=51.
        assert_eq!(&frame[4..8], &((46 + idx) as u32).to_le_bytes());
        assert!(
            matches!(
                prefix_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "prefix-only decoder must skip variant {}",
            46 + idx
        );
        assert!(
            matches!(
                pre_stream_report_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "pre-3A decoder must skip variant {}",
            46 + idx
        );
        assert_eq!(decode_control(&frame).unwrap(), *message);
    }
}

#[test]
fn cursor_state_variant_appends_after_clipboard_and_round_trips() {
    assert_eq!(FEATURE_CURSOR_SHAPE, 1 << 13);
    assert_ne!(our_features() & FEATURE_CURSOR_SHAPE, 0);
    assert_eq!(CursorShape::default(), CursorShape::Default);

    let expected_shapes = [
        (0u32, CursorShape::Default, "default"),
        (1, CursorShape::Text, "text"),
        (2, CursorShape::Pointer, "pointer"),
        (3, CursorShape::Wait, "wait"),
        (4, CursorShape::Progress, "progress"),
        (5, CursorShape::Crosshair, "crosshair"),
        (6, CursorShape::ResizeNwSe, "nwse"),
        (7, CursorShape::ResizeNeSw, "nesw"),
        (8, CursorShape::ResizeEw, "ew"),
        (9, CursorShape::ResizeNs, "ns"),
        (10, CursorShape::Move, "move"),
        (11, CursorShape::NotAllowed, "not_allowed"),
        (12, CursorShape::Help, "help"),
        (13, CursorShape::Hidden, "hidden"),
    ];
    for (wire_idx, shape, name) in expected_shapes {
        assert_eq!(shape.as_str(), name);
        assert_eq!(CursorShape::from_name(name), Some(shape));
        assert_eq!(
            encode(&shape).unwrap(),
            wire_idx.to_le_bytes().to_vec(),
            "CursorShape::{shape:?} wire index must be frozen at {wire_idx}"
        );

        let msg = ControlMessage::CursorState {
            shape,
            locked: shape == CursorShape::Hidden,
        };
        let frame = encode_control(&msg).unwrap();
        // Strictly after ClipboardFilesMounted (variant 53): wire index 54.
        assert_eq!(&frame[4..8], &54u32.to_le_bytes());
        assert!(
            matches!(
                prefix_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "prefix-only decoder must skip CursorState"
        );
        assert!(
            matches!(
                pre_stream_report_decode_control(&frame),
                Err(ControlReadError::Unknown)
            ),
            "pre-3A decoder must skip CursorState"
        );
        assert_eq!(decode_control(&frame).unwrap(), msg);
        let dbg = format!("{msg:?}");
        assert!(dbg.contains("CursorState"));
    }
    assert_eq!(CursorShape::from_name("unknown_cursor"), None);
}

#[test]
fn folder_transfer_feature_and_clipboard_entries_variant_append_and_round_trip() {
    #[derive(Deserialize)]
    #[allow(dead_code)]
    enum PreFolderClipboardMessage {
        Text(String),
        ImageChunk {
            image_id: u64,
            width: u32,
            height: u32,
            total_len: u32,
            offset: u32,
            data: Vec<u8>,
        },
        Files {
            batch_id: u64,
            files: Vec<ClipboardFileItem>,
        },
    }

    assert_eq!(FEATURE_FOLDER_TRANSFER, 1 << 14);
    assert_ne!(our_features() & FEATURE_FOLDER_TRANSFER, 0);

    let msg = ClipboardMessage::Entries {
        batch_id: 88,
        entries: vec![
            ClipboardFsEntry {
                path: r"C:\Work\ProjectA".into(),
                name: "ProjectA".into(),
                size: 1024 * 64,
                is_dir: true,
            },
            ClipboardFsEntry {
                path: r"C:\Work\readme.md".into(),
                name: "readme.md".into(),
                size: 512,
                is_dir: false,
            },
        ],
    };
    let frame = encode_clipboard(&msg).unwrap();
    // Variant 3 strictly after Text (0), ImageChunk (1), Files (2).
    assert_eq!(&frame[4..8], &3u32.to_le_bytes());
    assert!(
        decode::<CLIPBOARD_MAX_LEN, PreFolderClipboardMessage>(&frame[4..]).is_err(),
        "an older clipboard decoder without Entries must reject variant 3 as unknown"
    );
    assert_eq!(decode_clipboard(&frame).unwrap(), msg);
}

#[test]
fn system_health_variant_appends_after_cursor_state_and_round_trips() {
    let long_raw = format!("16核 · 内存 12/32 GB · {}", "盘".repeat(200));
    let clamped = clamp_health_summary(&long_raw);
    assert_eq!(clamped.chars().count(), SYSTEM_HEALTH_MAX_CHARS);
    assert_eq!(SYSTEM_HEALTH_MAX_CHARS, 160);

    let msg = ControlMessage::SystemHealth {
        summary: "16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天".into(),
    };
    let frame = encode_control(&msg).unwrap();
    // Strictly after CursorState (variant 54): wire index 55.
    assert_eq!(&frame[4..8], &55u32.to_le_bytes());
    assert!(
        matches!(
            prefix_decode_control(&frame),
            Err(ControlReadError::Unknown)
        ),
        "prefix-only decoder must skip SystemHealth"
    );
    assert!(
        matches!(
            pre_stream_report_decode_control(&frame),
            Err(ControlReadError::Unknown)
        ),
        "pre-3A decoder must skip SystemHealth"
    );
    assert_eq!(decode_control(&frame).unwrap(), msg);
    let dbg = format!("{msg:?}");
    assert!(dbg.contains("SystemHealth"));
    assert!(dbg.contains("16核"));
}

#[test]
fn device_tags_and_health_cache_sanitize_and_persist_in_settings() {
    use yq_core::settings::{
        MAX_DEVICE_TAG_CHARS, MAX_DEVICE_TAGS, SettingsStore, sanitize_device_tags,
        sanitize_health_summary,
    };

    assert_eq!(MAX_DEVICE_TAGS, 6);
    assert_eq!(MAX_DEVICE_TAG_CHARS, 16);

    let raw_tags = [
        "  公司  ",
        "",
        "   ",
        "公司",
        "这是一个超过十六个字符长度的超长设备分组标签测试",
        "服务器",
        "客户",
        "开发机",
        "家里",
        "第七个多余标签",
    ];
    let cleaned = sanitize_device_tags(raw_tags);
    assert_eq!(cleaned.len(), 6);
    assert_eq!(cleaned[0], "公司");
    assert_eq!(cleaned[1].chars().count(), 16);
    assert_eq!(cleaned[2], "服务器");
    assert_eq!(cleaned[3], "客户");
    assert_eq!(cleaned[4], "开发机");
    assert_eq!(cleaned[5], "家里");

    let dir = tempfile::tempdir().unwrap();
    let store = SettingsStore::open(dir.path()).unwrap();
    let saved_tags = store.set_device_tags("123 456 789", raw_tags).unwrap();
    assert_eq!(saved_tags, cleaned);

    let raw_health = format!("  16核 · 内存 12/32 GB\n\r{}", "余".repeat(200));
    let saved_health = store
        .cache_device_health("123-456-789", &raw_health)
        .unwrap();
    assert!(saved_health.chars().count() <= 160);
    assert!(!saved_health.contains('\n'));
    assert_eq!(saved_health, sanitize_health_summary(&raw_health));

    let loaded = store.load().unwrap();
    assert_eq!(loaded.device_tags.get("123456789"), Some(&cleaned));
    assert_eq!(
        loaded.device_health_cache.get("123456789"),
        Some(&saved_health)
    );

    // Clearing tags removes the map entry so settings.json stays compact.
    let cleared = store
        .set_device_tags("123\u{2009}456\u{2009}789", ["  ", ""])
        .unwrap();
    assert!(cleared.is_empty());
    assert!(!store.load().unwrap().device_tags.contains_key("123456789"));
}

#[test]
fn virtual_display_feature_and_control_variants_append_and_round_trip() {
    assert_eq!(FEATURE_VIRTUAL_DISPLAY, 1 << 15);
    assert_ne!(our_features() & FEATURE_VIRTUAL_DISPLAY, 0);
    assert_eq!(VirtualDisplayMode::default(), VirtualDisplayMode::Off);

    let expected_modes = [
        (0u32, VirtualDisplayMode::Off, "off"),
        (1, VirtualDisplayMode::MatchClient, "match"),
        (2, VirtualDisplayMode::ExtendSecond, "extend"),
    ];
    for (wire_idx, mode, name) in expected_modes {
        assert_eq!(mode.as_str(), name);
        assert_eq!(VirtualDisplayMode::from_name(name), Some(mode));
        assert_eq!(
            encode(&mode).unwrap(),
            wire_idx.to_le_bytes().to_vec(),
            "VirtualDisplayMode::{mode:?} wire index must be frozen at {wire_idx}"
        );
    }
    assert_eq!(VirtualDisplayMode::from_name("invalid"), None);

    let set_msg = ControlMessage::SetVirtualDisplay {
        mode: VirtualDisplayMode::ExtendSecond,
        width: 2560,
        height: 1600,
        refresh_hz: 120,
    };
    let state_msg = ControlMessage::VirtualDisplayState {
        mode: VirtualDisplayMode::Off,
        driver_ready: false,
        active_display_id: 0,
        width: 1920,
        height: 1080,
        message: "被控端未安装虚拟显示器驱动（MttVDD），暂无法开启扩展副屏".into(),
    };

    let set_frame = encode_control(&set_msg).unwrap();
    let state_frame = encode_control(&state_msg).unwrap();
    // Strictly after SystemHealth (variant 55): wire indices 56 and 57.
    assert_eq!(&set_frame[4..8], &56u32.to_le_bytes());
    assert_eq!(&state_frame[4..8], &57u32.to_le_bytes());

    for frame in [&set_frame, &state_frame] {
        assert!(
            matches!(prefix_decode_control(frame), Err(ControlReadError::Unknown)),
            "prefix-only decoder must skip virtual display control variant"
        );
        assert!(
            matches!(
                pre_stream_report_decode_control(frame),
                Err(ControlReadError::Unknown)
            ),
            "pre-3A decoder must skip virtual display control variant"
        );
    }

    assert_eq!(decode_control(&set_frame).unwrap(), set_msg);
    assert_eq!(decode_control(&state_frame).unwrap(), state_msg);

    let set_dbg = format!("{set_msg:?}");
    let state_dbg = format!("{state_msg:?}");
    assert!(set_dbg.contains("SetVirtualDisplay"));
    assert!(state_dbg.contains("VirtualDisplayState"));
}

#[test]
fn desktop_extensions_require_opt_in_and_append_after_first_input_receipt() {
    assert_eq!(FEATURE_VIRTUAL_DISPLAY_FOLLOW, 1 << 26);
    assert_eq!(our_features() & FEATURE_VIRTUAL_DISPLAY_FOLLOW, 0);
    assert_eq!(FEATURE_INPUT_ECHO, 1 << 27);
    assert_eq!(our_features() & FEATURE_INPUT_ECHO, 0);
    assert_eq!(FEATURE_REMOTE_POWER, 1 << 28);
    assert_eq!(our_features() & FEATURE_REMOTE_POWER, 0);
    let request_id = u64::MAX - 1;
    let cases = [
        ControlMessage::FirstInputApplied,
        ControlMessage::ResizeVirtualDisplay {
            request_id,
            display_id: 1,
            width: 1610,
            height: 900,
            refresh_hz: 60,
        },
        ControlMessage::VirtualDisplayResized {
            request_id,
            accepted: true,
            mode: VirtualDisplayMode::ExtendSecond,
            driver_ready: true,
            active_display_id: 1,
            width: 1600,
            height: 900,
            message: "已匹配临近分辨率".to_owned(),
        },
        ControlMessage::InputApplied {
            sent_ns: 123,
            applied_ns: 456,
        },
        ControlMessage::PowerRequest {
            action: PowerAction::Restart,
        },
        ControlMessage::PowerResult {
            action: PowerAction::Shutdown,
            error: Some("系统拒绝了请求".to_owned()),
        },
    ];
    for (index, msg) in (67u32..).zip(cases) {
        let frame = encode_control(&msg).unwrap();
        assert_eq!(&frame[4..8], &index.to_le_bytes());
        assert!(frame.len() - 4 <= CONTROL_MAX_LEN);
        assert!(matches!(
            prefix_decode_control(&frame),
            Err(ControlReadError::Unknown)
        ));
        assert_eq!(decode_control(&frame).unwrap(), msg);
    }
}
