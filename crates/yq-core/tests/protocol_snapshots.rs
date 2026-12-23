use std::path::PathBuf;

use yq_core::protocol::{
    AUDIO_CODEC_OPUS, AudioFormat, Capabilities, ControlMessage, DisplayEntry, DisplayInfo,
    FEATURE_AUDIO, FEATURE_FILE_TRANSFER, FEATURE_MULTI_DISPLAY, FILE_CHUNK_LEN, FILE_STREAMS,
    FLAG_KEYFRAME, FileEntry, FileListing, FileReject, FrameHeader, PROTOCOL_VERSION,
    ReceiverReport, SHARD_HEADER_LEN, ShardHeader, StreamReport, TransferId, encode_control,
    permission,
};

/// 计划 2B 的十个文件用例共用的 transfer_id：随意但固定，与 file_protocol.rs 相同。
const TRANSFER_ID: TransferId = [
    0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
];

#[test]
fn frame_header_layout_is_frozen() {
    let h = FrameHeader {
        seq: 1,
        capture_ns: 2,
        codec: 0,
        flags: FLAG_KEYFRAME,
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: 65536,
    };
    // 手写的小端布局：这就是线上格式，改它就是改协议。
    let expected: [u8; 27] = [
        1, 0, 0, 0, 0, 0, 0, 0, // seq
        2, 0, 0, 0, 0, 0, 0, 0, // capture_ns
        0, // codec
        1, // flags
        0, // display_id
        0x80, 0x07, // width
        0x38, 0x04, // height
        0, 0, 1, 0, // payload_len
    ];
    assert_eq!(h.encode(), expected);
    assert_eq!(FrameHeader::decode(&expected).unwrap(), h);
}

#[test]
fn shard_header_layout_is_frozen() {
    let h = ShardHeader {
        stripe: 3,
        stripes: 8,
        k: 16,
        m: 4,
        shard_bytes: 1024,
        last_bytes: 700,
    };
    // 手写的小端布局：这就是线上格式，改它就是改协议。不引入 .bin 快照，
    // 12 个字节逐个断言。
    let expected: [u8; SHARD_HEADER_LEN] = [
        3, // stripe
        8, // stripes
        16, 0, // k
        4, 0, // m
        0, 4, // shard_bytes：1024 的小端
        188, 2, 0, 0, // last_bytes：700 的小端
    ];
    assert_eq!(h.encode(), expected);
    assert_eq!(ShardHeader::decode(&expected), h);
}

fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
        .join(name)
}

#[test]
fn control_messages_match_their_snapshots() {
    let caps = Capabilities {
        codecs: vec![0],
        max_width: 3840,
        max_height: 2160,
    };
    let display = DisplayInfo {
        display_id: 0,
        width: 1920,
        height: 1080,
    };
    let cases: [(&str, ControlMessage); 27] = [
        // 版本 1 的 Hello 留着：它钉住"版本 1 的对端被拒绝"的测试用的就是这些字节。
        (
            "hello_v1.bin",
            ControlMessage::Hello {
                version: 1,
                token: [7; 32],
                capabilities: caps.clone(),
                permission: permission::VIEW,
            },
        ),
        (
            "hello_v2.bin",
            ControlMessage::Hello {
                version: 2,
                token: [7; 32],
                capabilities: caps,
                permission: permission::CONTROL,
            },
        ),
        (
            "welcome_v2.bin",
            ControlMessage::Welcome {
                version: 2,
                display,
                codec: 0,
                width: 1920,
                height: 1080,
                granted: permission::VIEW,
            },
        ),
        (
            "receiver_report_v1.bin",
            ControlMessage::ReceiverReport(ReceiverReport {
                received: 10,
                decoded: 9,
                dropped_stale: 1,
                late: 0,
                last_decoded_seq: 9,
            }),
        ),
        ("authorizing_v1.bin", ControlMessage::Authorizing),
        (
            "set_clipboard_sync_v1.bin",
            ControlMessage::SetClipboardSync { enabled: true },
        ),
        // 特性协商：三个已命名的位一起钉住 u64 字段的宽度与字节序。
        (
            "features_v1.bin",
            ControlMessage::Features {
                flags: FEATURE_FILE_TRANSFER | FEATURE_AUDIO | FEATURE_MULTI_DISPLAY,
            },
        ),
        // 计划 2C：显示器与音频。七个变体按追加顺序钉死；合并后的次序是
        // 2C 的七个在前、2B 的十个在后，重出的快照按这个次序。
        (
            "display_list_v1.bin",
            ControlMessage::DisplayList {
                displays: vec![DisplayEntry {
                    info: DisplayInfo {
                        display_id: 0,
                        width: 3072,
                        height: 1920,
                    },
                    name: "Display 0".into(),
                    x: 0,
                    y: 0,
                    refresh_mhz: 60_000,
                    scale_permille: 1500,
                }],
            },
        ),
        (
            "select_display_v1.bin",
            ControlMessage::SelectDisplay { display_id: 1 },
        ),
        (
            "display_switched_v1.bin",
            ControlMessage::DisplaySwitched {
                display_id: 1,
                width: 1920,
                height: 1080,
            },
        ),
        (
            "audio_request_v1.bin",
            ControlMessage::AudioRequest { on: true },
        ),
        (
            "audio_started_v1.bin",
            ControlMessage::AudioStarted {
                format: AudioFormat {
                    sample_rate: 48_000,
                    channels: 2,
                    frame_ms: 20,
                    codec: AUDIO_CODEC_OPUS,
                },
            },
        ),
        (
            "audio_refused_v1.bin",
            ControlMessage::AudioRefused {
                reason: "audio capture unavailable".into(),
            },
        ),
        (
            "set_speaker_mute_v1.bin",
            ControlMessage::SetSpeakerMute {
                muted: true,
                restore_on_end: true,
            },
        ),
        // 计划 2B：文件传输的十个变体，接在计划 2C 的七个之后；合并把 2B
        // 的索引推后了七位，快照已用 YQ_BLESS=1 重出（值与 file_protocol.rs
        // 相同）。
        (
            "file_offer_v1.bin",
            ControlMessage::FileOffer {
                transfer_id: TRANSFER_ID,
                name: "报告.docx".into(),
                size: 0x0102_0304_0506_0708,
                sha256: [0xA5; 32],
                chunk_len: FILE_CHUNK_LEN,
                streams: FILE_STREAMS,
            },
        ),
        (
            "file_answer_v1.bin",
            ControlMessage::FileAnswer {
                transfer_id: TRANSFER_ID,
                accepted: false,
                resume_offset: 0x0000_0000_0001_0000,
                reason: Some(FileReject::Busy),
            },
        ),
        (
            "file_cancel_v1.bin",
            ControlMessage::FileCancel {
                transfer_id: TRANSFER_ID,
            },
        ),
        (
            "file_done_v1.bin",
            ControlMessage::FileDone {
                transfer_id: TRANSFER_ID,
            },
        ),
        (
            "file_error_v1.bin",
            ControlMessage::FileError {
                transfer_id: TRANSFER_ID,
                reason: FileReject::HashMismatch,
            },
        ),
        (
            "file_browse_v1.bin",
            ControlMessage::FileBrowse {
                request_id: 0x0102_0304,
                path: "文档".into(),
            },
        ),
        (
            "file_listing_v1.bin",
            ControlMessage::FileListing(FileListing {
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
            }),
        ),
        (
            "file_mkdir_v1.bin",
            ControlMessage::FileMkdir {
                request_id: 0x1122_3344,
                path: "新建文件夹".into(),
            },
        ),
        (
            "file_pull_v1.bin",
            ControlMessage::FilePull {
                request_id: 0x5566_7788,
                path: "文档/报告.docx".into(),
            },
        ),
        (
            "file_op_result_v1.bin",
            ControlMessage::FileOpResult {
                request_id: 0x0102_0304,
                error: "磁盘已满".into(),
            },
        ),
        // 计划 2A：密码质询与证明。变体的字节随追加次序而定：合并后以第一次
        // 快照运行为准，此后冻结——计划 2C 与 2B 先合入，把这两个变体从 12、13
        // 推到了 29、30，两个快照随之重出一次。
        (
            "password_challenge_v1.bin",
            ControlMessage::PasswordChallenge {
                salt: [1; 16],
                nonce: [2; 32],
            },
        ),
        (
            "password_proof_v1.bin",
            ControlMessage::PasswordProof {
                client_nonce: [3; 16],
                proof: [4; 32],
            },
        ),
        // 计划 3A：接收端的流级账目，紧跟在计划 2A 的两个之后（线上序号 31）。
        (
            "stream_report_v1.bin",
            ControlMessage::StreamReport(StreamReport {
                completed_bytes: 1_234_567,
                late_holed: 3,
                late_starved: 11,
                last_keyframe_seq: 900,
                fec_recovered: 0,
                parity_bytes: 0,
            }),
        ),
    ];
    for (name, msg) in &cases {
        let bytes = encode_control(msg).unwrap();
        let path = snapshot_path(name);
        if std::env::var("YQ_BLESS").is_ok() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &bytes).unwrap();
        }
        let on_disk = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("snapshot {name} missing at {}: {e}", path.display()));
        assert_eq!(
            bytes, on_disk,
            "control message {name} drifted from its frozen snapshot"
        );
    }
}

#[test]
fn protocol_version_is_2() {
    assert_eq!(PROTOCOL_VERSION, 2);
}
