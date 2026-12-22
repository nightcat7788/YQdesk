use std::path::PathBuf;

use yq_core::protocol::{
    AUDIO_CODEC_OPUS, AudioFormat, Capabilities, ControlMessage, DisplayEntry, DisplayInfo,
    FEATURE_AUDIO, FEATURE_FILE_TRANSFER, FEATURE_MULTI_DISPLAY, FLAG_KEYFRAME, FrameHeader,
    PROTOCOL_VERSION, ReceiverReport, encode_control, permission,
};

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
    let cases: [(&str, ControlMessage); 14] = [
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
        // 计划 2C：显示器与音频。七个变体按追加顺序钉死；合并时控制者按
        // 2A→2B→2C 重出全部快照。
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
