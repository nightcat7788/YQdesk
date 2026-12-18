use std::path::PathBuf;

use yq_core::protocol::{
    Capabilities, ControlMessage, DisplayInfo, FLAG_KEYFRAME, FrameHeader, ReceiverReport,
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
    let cases: [(&str, ControlMessage); 3] = [
        (
            "hello_v1.bin",
            ControlMessage::Hello {
                version: 1,
                token: [7; 32],
                capabilities: Capabilities {
                    codecs: vec![0],
                    max_width: 3840,
                    max_height: 2160,
                },
                permission: permission::VIEW,
            },
        ),
        (
            "welcome_v1.bin",
            ControlMessage::Welcome {
                version: 1,
                display: DisplayInfo {
                    display_id: 0,
                    width: 1920,
                    height: 1080,
                },
                codec: 0,
                width: 1920,
                height: 1080,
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
