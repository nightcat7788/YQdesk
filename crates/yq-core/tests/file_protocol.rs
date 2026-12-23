//! 文件传输线上格式的钉子：十个变体对各自的冻结快照、分块帧的字节布局、
//! 列表条目上限。
//!
//! 快照是任务内一次性生成的（file_parse_fuzz.rs 的 dump_file_snapshots_once，
//! 用完即删）；合并时若枚举次序变动，由控制者经 protocol_snapshots.rs 的
//! `YQ_BLESS=1` 重生成，本文件只比对。

use std::path::PathBuf;

use yq_core::protocol::{
    CONTROL_MAX_LEN, ChunkHeaderError, ControlMessage, FEATURE_FILE_TRANSFER, FILE_CHUNK_LEN,
    FILE_LIST_MAX_ENTRIES, FILE_NAME_MAX, FILE_STREAMS, FileEntry, FileListing, FileReject,
    TransferId, decode_chunk_header, encode_chunk_header, encode_control, our_features,
};

/// 本文件全部用例共用的 transfer_id：随意但固定。
const TRANSFER_ID: TransferId = [
    0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
];

fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
        .join(name)
}

#[test]
fn control_file_variants_match_their_snapshots() {
    // 模式同 protocol_snapshots：encode_control 后与 tests/snapshots/file_*.bin 比对。
    // 值随意但固定：宽整数钉住字节序与宽度，中文名钉住 UTF-8，两条目录项钉住
    // Vec 与 bool 的编码。
    let cases: [(&str, ControlMessage); 10] = [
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
    ];
    for (name, msg) in &cases {
        let bytes = encode_control(msg).unwrap();
        let path = snapshot_path(name);
        let on_disk = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("snapshot {name} missing at {}: {e}", path.display()));
        assert_eq!(
            bytes, on_disk,
            "control message {name} drifted from its frozen snapshot"
        );
    }
}

#[test]
fn the_chunk_header_layout_is_frozen() {
    let bytes = encode_chunk_header(0x0102_0304_0506_0708, FILE_CHUNK_LEN);
    let mut expected = 0x0102_0304_0506_0708u64.to_le_bytes().to_vec();
    expected.extend_from_slice(&FILE_CHUNK_LEN.to_le_bytes());
    assert_eq!(bytes, expected.as_slice());
    assert_eq!(
        decode_chunk_header(&bytes).unwrap(),
        (0x0102_0304_0506_0708, FILE_CHUNK_LEN)
    );
}

#[test]
fn a_chunk_header_above_the_cap_is_rejected() {
    let bytes = encode_chunk_header(0, FILE_CHUNK_LEN + 1);
    assert!(matches!(
        decode_chunk_header(&bytes),
        Err(ChunkHeaderError::TooLarge)
    ));
}

#[test]
fn a_full_listing_stays_inside_one_control_frame() {
    // 233 是 64 KiB 框内的实测上限（每个条目 280 B，29 + 233 × 280 = 65,269 B；234 起 65,549 B 超界）；
    // 常量取 224 留非空 path/error 的余量。
    let entries: Vec<FileEntry> = (0..FILE_LIST_MAX_ENTRIES)
        .map(|_| FileEntry {
            name: "n".repeat(FILE_NAME_MAX),
            is_dir: false,
            size: 1,
            modified_ms: 0,
        })
        .collect();
    let frame = encode_control(&ControlMessage::FileListing(FileListing {
        path: String::new(),
        error: String::new(),
        truncated: false,
        entries,
    }))
    .unwrap();
    assert!(
        frame.len() <= CONTROL_MAX_LEN,
        "frame is {} bytes",
        frame.len()
    );
}

/// 计划 2B 的 Task 8：端到端传输、暂停、取消、队列、重连续传、被控端接线与限速链路上
/// 的优先级（Task 5–7、11）都成立之后，本构建对每个会话宣告文件传输位。
#[test]
fn this_build_announces_file_transfer() {
    assert_ne!(our_features() & FEATURE_FILE_TRANSFER, 0);
}
