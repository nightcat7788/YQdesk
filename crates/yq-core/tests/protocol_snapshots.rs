use std::path::PathBuf;

use yq_core::protocol::{
    Capabilities, ControlMessage, DisplayInfo, FEATURE_AUDIO, FEATURE_FILE_TRANSFER,
    FEATURE_MULTI_DISPLAY, FLAG_KEYFRAME, FrameHeader, PROTOCOL_VERSION, ReceiverReport,
    encode_control, permission,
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
    let cases: [(&str, ControlMessage); 9] = [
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
        // 变体的字节随追加次序而定：合并后以第一次快照运行为准，此后冻结。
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
