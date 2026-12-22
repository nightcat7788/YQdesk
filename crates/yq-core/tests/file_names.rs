//! 文件传输本文件系统层的钉子（Task 2）：对端名字安全（`check_peer_name`、
//! `collision_free`）与接收落盘（`Sink`：乱序写、断点续传、整读哈希校验、
//! 越界与超限拒绝）。全部用 tempfile 的临时目录，绝不碰真实的 Downloads。

use yq_core::file::sink::publish_noclobber;
use yq_core::file::{OfferMeta, Sink, SinkError, check_peer_name, collision_free};
use yq_core::protocol::{FILE_CHUNK_LEN, FILE_MAX_SIZE, FILE_STREAMS, FileReject};

// ---------- 名字安全 ----------

#[test]
fn a_peer_name_never_leaves_the_directory() {
    for bad in [
        "..\\x", "../x", "a/b", "a\\b", "C:\\x", "C:x", "..", ".", "", "a:x", "\u{0}a",
    ] {
        assert_eq!(
            check_peer_name(bad),
            Err(FileReject::NameRejected),
            "{bad:?}"
        );
    }
}

#[test]
fn reserved_device_names_are_rejected() {
    for bad in ["CON", "con.txt", "Nul", "COM1", "lpt9.TXT", "aux"] {
        assert_eq!(
            check_peer_name(bad),
            Err(FileReject::NameRejected),
            "{bad:?}"
        );
    }
    assert_eq!(check_peer_name("console.txt"), Ok(())); // 前缀不算
}

#[test]
fn a_trailing_dot_or_space_is_rejected() {
    assert_eq!(check_peer_name("a.txt."), Err(FileReject::NameRejected));
    assert_eq!(check_peer_name("a.txt "), Err(FileReject::NameRejected));
    assert_eq!(check_peer_name("a.txt"), Ok(()));
}

#[test]
fn absolute_and_unc_paths_are_rejected() {
    // 盘符与 UNC 前缀的变体：都含分隔符或冒号，但单独钉住——防止未来把
    // 检查改写成"按成分拆分"时漏掉这些形状。
    for bad in [
        "\\\\server\\share\\x",
        "\\\\?\\C:\\x",
        "\\.\\x",
        "C:/x",
        "/etc/passwd",
        "//x",
    ] {
        assert_eq!(
            check_peer_name(bad),
            Err(FileReject::NameRejected),
            "{bad:?}"
        );
    }
}

#[test]
fn windows_forbidden_characters_are_rejected() {
    // Windows 禁止的六个标点（<>":|?*）与控制字符。简报逐字列的是 /、\、:
    // 与 <0x20；裁决：一并拒绝，宁可回 NameRejected 也绝不静默改写。
    for bad in [
        "a<b", "a>b", "a\"b", "a|b", "a?b", "a*b", "\u{1}a", "a\u{7f}", "\u{9}tab",
    ] {
        assert_eq!(
            check_peer_name(bad),
            Err(FileReject::NameRejected),
            "{bad:?}"
        );
    }
    assert_eq!(check_peer_name("报告.docx"), Ok(())); // 非 ASCII 的普通名字放行
}

#[test]
fn an_over_long_name_is_rejected() {
    assert_eq!(check_peer_name(&"a".repeat(255)), Ok(())); // 恰好 255 字节放行
    assert_eq!(
        check_peer_name(&"a".repeat(256)),
        Err(FileReject::NameRejected)
    );
}

#[test]
fn a_second_file_with_the_same_name_is_renamed_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"first").unwrap();
    assert_eq!(
        collision_free(dir.path(), "a.txt"),
        dir.path().join("a (2).txt")
    );
    std::fs::write(dir.path().join("a (2).txt"), b"second").unwrap();
    assert_eq!(
        collision_free(dir.path(), "a.txt"),
        dir.path().join("a (3).txt")
    );
    assert_eq!(
        collision_free(dir.path(), "b.txt"),
        dir.path().join("b.txt")
    );
}

#[test]
fn a_case_insensitive_collision_is_renamed() {
    // NTFS 不分大小写：a.txt 存在时 A.TXT 也必须避让——在大小写敏感的
    // 文件系统上同样如此（裁决：收到的文件绝不覆盖）。
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"first").unwrap();
    assert_eq!(
        collision_free(dir.path(), "A.TXT"),
        dir.path().join("A (2).TXT")
    );
}

#[test]
fn a_suffixed_name_stays_inside_the_byte_bound() {
    // 251 字节的词干 + ".txt" 恰好 255 字节；被占用时加上 " (2)" 之后
    // 仍必须 ≤ 255 字节且保住扩展名——否则 finalize 会以一个模糊的
    // Io 失败收场（Task 2 评审：加后缀时按字节裁词干）。
    let dir = tempfile::tempdir().unwrap();
    let name = format!("{}.txt", "a".repeat(251));
    assert_eq!(name.len(), 255);
    std::fs::write(dir.path().join(&name), b"first").unwrap();
    let free = collision_free(dir.path(), &name);
    let fitted = free.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        fitted.len() <= 255,
        "suffixed name must stay within the bound: {} bytes",
        fitted.len()
    );
    assert!(fitted.ends_with(".txt"), "{fitted}");
    assert!(fitted.contains(" (2)"), "{fitted}");

    // 多字节词干在字节边界上裁剪，绝不劈开一个字符。
    let name = format!("{}.txt", "é".repeat(125) + "a"); // 251 字节
    std::fs::write(dir.path().join(&name), b"second").unwrap();
    let free = collision_free(dir.path(), &name);
    let fitted = free.file_name().unwrap().to_string_lossy().into_owned();
    assert!(fitted.len() <= 255, "{} bytes", fitted.len());
    assert!(fitted.ends_with(".txt"), "{fitted}");
    assert!(fitted.contains(" (2)"), "{fitted}");
}

// ---------- Sink ----------

fn hash_of(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_slice());
    out
}

/// 简报的固定形状：id [7;16]、名字 f.bin、哈希先放占位值（要真实哈希的
/// 用例自己覆盖）、chunk_len 与 streams 用线上的常量。
fn meta(size: u64) -> OfferMeta {
    OfferMeta {
        id: [7; 16],
        name: "f.bin".into(),
        size,
        sha256: [0xAA; 32],
        chunk_len: FILE_CHUNK_LEN,
        streams: FILE_STREAMS,
    }
}

#[test]
fn a_transfer_writes_out_of_order_and_finalizes() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![7u8; 1000];
    let mut m = meta(1000);
    m.sha256 = hash_of(&data);
    let mut sink = Sink::open(dir.path(), &m).unwrap();
    assert!(!sink.complete());
    sink.write_chunk(500, &data[500..]).unwrap(); // 先到后半
    sink.write_chunk(0, &data[..500]).unwrap(); // 再到前半
    assert!(sink.complete());
    let path = sink.finalize().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), data);
    assert!(
        !dir.path().join("f.bin.part.yq").exists(),
        "sidecar data must be gone"
    );
}

#[test]
fn a_file_planted_at_the_target_is_not_overwritten() {
    // finalize 的最后一步必须由文件系统在链接那一刻决定"存不存在"：
    // 接收目录里已有 f.bin → 新文件落成 f (2).bin，被占文件的字节
    // 原样不动（裁决 R-2B-4：收到的文件绝不覆盖）。
    let dir = tempfile::tempdir().unwrap();
    let data = vec![5u8; 300];
    let mut m = meta(300);
    m.sha256 = hash_of(&data);
    std::fs::write(dir.path().join("f.bin"), b"planted").unwrap();
    let mut sink = Sink::open(dir.path(), &m).unwrap();
    sink.write_chunk(0, &data).unwrap();
    let path = sink.finalize().unwrap();
    assert_eq!(path, dir.path().join("f (2).bin"));
    assert_eq!(std::fs::read(&path).unwrap(), data);
    assert_eq!(std::fs::read(dir.path().join("f.bin")).unwrap(), b"planted");
}

#[test]
fn a_name_taken_between_choice_and_link_moves_to_the_next() {
    // 竞态窗口的直接钉子：文件在"选好名字"之后、"链接"之前落进来——
    // 第一个候选链接时被文件系统拒绝 → 直接跳到下一个 (n)，绝不覆盖
    // 已占文件（R-2B-4 的最后一步是 hard_link，由文件系统裁决）。
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f.bin"), b"planted1").unwrap();
    std::fs::write(dir.path().join("f (2).bin"), b"planted2").unwrap();
    let temp = dir.path().join("f.bin.part.yq");
    std::fs::write(&temp, b"payload").unwrap();
    let path = publish_noclobber(&temp, dir.path(), "f.bin").unwrap();
    assert_eq!(path, dir.path().join("f (3).bin"));
    assert_eq!(std::fs::read(&path).unwrap(), b"payload");
    assert_eq!(
        std::fs::read(dir.path().join("f.bin")).unwrap(),
        b"planted1"
    );
    assert_eq!(
        std::fs::read(dir.path().join("f (2).bin")).unwrap(),
        b"planted2"
    );
    assert!(!temp.exists(), "the temp name must be gone after publish");
}

#[test]
fn a_resume_only_accepts_the_same_content() {
    // 写一半、不 finalize 也不 discard，直接丢弃（模拟断线）：半成品与
    // sidecar 留在目录里。再 open——sha256 与 size 都相同 → 续传，
    // resume_offset > 0；只有 sha256 不同（size 相同）→ 新起炉灶，偏移 0。
    let dir = tempfile::tempdir().unwrap();
    let mut m = meta(1000);
    m.sha256 = hash_of(&[7u8; 1000]);
    let mut sink = Sink::open(dir.path(), &m).unwrap();
    sink.write_chunk(0, &[7u8; 500]).unwrap();
    drop(sink);

    let again = Sink::open(dir.path(), &m).unwrap();
    assert_eq!(again.resume_offset(), 500);
    drop(again);

    let mut other = m.clone();
    other.sha256 = [0x55; 32];
    let fresh = Sink::open(dir.path(), &other).unwrap();
    assert_eq!(fresh.resume_offset(), 0);
}

#[test]
fn a_corrupted_part_file_fails_the_hash() {
    // 半成品里翻转一个字节，补齐其余范围后 finalize 必须回 HashMismatch，
    // 且半成品与 sidecar 都被删除（坏数据不留着害下一次续传）。
    let dir = tempfile::tempdir().unwrap();
    let data = vec![3u8; 1000];
    let mut m = meta(1000);
    m.sha256 = hash_of(&data);
    let mut sink = Sink::open(dir.path(), &m).unwrap();
    sink.write_chunk(0, &data[..500]).unwrap();
    drop(sink);

    let part = dir.path().join("f.bin.part.yq");
    let mut bytes = std::fs::read(&part).unwrap();
    bytes[10] ^= 0xFF;
    std::fs::write(&part, &bytes).unwrap();

    let mut sink = Sink::open(dir.path(), &m).unwrap(); // 按 sidecar 续传
    assert_eq!(sink.resume_offset(), 500);
    sink.write_chunk(500, &data[500..]).unwrap();
    assert!(sink.complete());
    match sink.finalize() {
        Err(SinkError::Rejected(FileReject::HashMismatch)) => {}
        other => panic!("expected HashMismatch, got {other:?}"),
    }
    assert!(!part.exists(), "corrupted part must be deleted");
    assert!(
        !dir.path().join("f.bin.part.yq.json").exists(),
        "sidecar must be deleted"
    );
}

#[test]
fn a_corrupted_sidecar_means_start_over() {
    // sidecar 的 JSON 必须容忍地读：坏了/旧了就是从头再来，绝不 panic。
    let dir = tempfile::tempdir().unwrap();
    let mut m = meta(100);
    m.sha256 = hash_of(&[9u8; 100]);
    let mut sink = Sink::open(dir.path(), &m).unwrap();
    sink.write_chunk(0, &[9u8; 40]).unwrap();
    drop(sink);
    std::fs::write(dir.path().join("f.bin.part.yq.json"), b"{not json").unwrap();
    let sink = Sink::open(dir.path(), &m).unwrap();
    assert_eq!(sink.resume_offset(), 0);
}

#[test]
fn an_offer_above_the_size_cap_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        Sink::open(dir.path(), &meta(FILE_MAX_SIZE + 1)),
        Err(SinkError::Rejected(FileReject::TooLarge))
    ));
}

#[test]
fn a_chunk_past_the_offered_size_is_rejected() {
    // offset + len 超过 offer 的 size：write_chunk 回 Rejected(TooLarge)，
    // part 文件的长度不增长（Windows 的 seek+write 越过 EOF 会零填，
    // 这里断言它从未发生）。恰好压线（offset + len == size）放行；
    // u64 溢出的 offset 也不 panic。
    let dir = tempfile::tempdir().unwrap();
    let m = meta(1000);
    let mut sink = Sink::open(dir.path(), &m).unwrap();
    let part = dir.path().join("f.bin.part.yq");
    assert_eq!(std::fs::metadata(&part).unwrap().len(), 0);
    assert!(matches!(
        sink.write_chunk(900, &[0u8; 101]),
        Err(SinkError::Rejected(FileReject::TooLarge))
    ));
    assert_eq!(std::fs::metadata(&part).unwrap().len(), 0);
    sink.write_chunk(999, &[1u8]).unwrap();
    assert_eq!(std::fs::metadata(&part).unwrap().len(), 1000);
    assert!(matches!(
        sink.write_chunk(u64::MAX, &[1u8]),
        Err(SinkError::Rejected(FileReject::TooLarge))
    ));
}

#[test]
fn a_rejected_offer_touches_no_disk() {
    // Review Focus 第 1 行：不落盘。名字被拒时，接收目录里零个新文件。
    let dir = tempfile::tempdir().unwrap();
    let mut m = meta(10);
    m.name = "../x".into();
    assert!(matches!(
        Sink::open(dir.path(), &m),
        Err(SinkError::Rejected(FileReject::NameRejected))
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
