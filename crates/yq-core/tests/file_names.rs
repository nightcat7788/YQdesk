//! 文件传输本文件系统层的钉子（Task 2、3）：对端名字安全（`check_peer_name`、
//! `collision_free`）、接收落盘（`Sink`：乱序写、断点续传、整读哈希校验、越界与
//! 超限拒绝）；发送侧与目录浏览（整读哈希、传输计划、按流步长的分块读、目录列举
//! 与建目录）。全部用临时目录，绝不碰真实的 Downloads。

use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio::sync::watch;

use yq_core::file::sink::publish_noclobber;
use yq_core::file::{
    OfferMeta, Sink, SinkError, check_peer_name, collision_free, hash_file, list_dir, make_dir,
    plan_transfer, send_stream, send_stream_into,
};
use yq_core::protocol::{
    FILE_CHUNK_LEN, FILE_LIST_MAX_ENTRIES, FILE_MAX_SIZE, FILE_STREAMS, FileReject,
};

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
fn a_chunk_landing_inside_a_hole_keeps_the_ranges_sorted() {
    // Task 5 评审 SF-1：先 [0,100)，再 [400,500)，再 [200,300)——第三笔
    // 写严格落进两侧都有既有范围的洞里。旧的 merge_range 把合并出的
    // 范围追加在尾部，ranges 失序（debug_assert 当场炸；release 下
    // complete()/resume_offset() 的首元素不再是 [0,…) 前缀，乱序传输
    // 永远挂死）。钉住：这个写法不炸、ranges 保持有序，补完剩余的洞
    // 之后 complete、finalize、逐字节相等全过。
    let dir = tempdir().unwrap();
    let data: Vec<u8> = (0..500u32).map(|i| (i % 251) as u8).collect();
    let mut m = meta(500);
    m.sha256 = hash_of(&data);
    let mut sink = Sink::open(dir.path(), &m).unwrap();
    sink.write_chunk(0, &data[..100]).unwrap(); // [0,100)
    sink.write_chunk(400, &data[400..]).unwrap(); // [400,500)
    sink.write_chunk(200, &data[200..300]).unwrap(); // 严格落在洞里
    assert!(!sink.complete(), "两个残余的洞还开着");
    sink.write_chunk(100, &data[100..200]).unwrap(); // [100,200)
    sink.write_chunk(300, &data[300..400]).unwrap(); // [300,400)
    assert!(sink.complete());
    let path = sink.finalize().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), data);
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

/// `send_stream` 只看 `size`/`chunk_len`/`streams`；id、name、sha256 随意但固定。
/// （Task 2 的 Sink 测试有自己的 `meta` 助手，名字错开以免合并时撞名。）
fn source_meta(size: u64) -> OfferMeta {
    OfferMeta {
        id: [0x09; 16],
        name: "f.bin".into(),
        size,
        sha256: [0x42; 32],
        chunk_len: FILE_CHUNK_LEN,
        streams: FILE_STREAMS,
    }
}

#[test]
fn hash_file_matches_sha256_of_the_whole_file() {
    // 8 MiB 缓冲的 1.5 倍以上：12 MiB + 137 B 的确定性伪随机内容，
    // 与一次性 digest 比对。
    let dir = tempdir().unwrap();
    let path = dir.path().join("big.bin");
    let mut data = vec![0u8; 12 * 1024 * 1024 + 137];
    let mut x: u32 = 0x1234_5678;
    for b in &mut data {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *b = (x >> 24) as u8;
    }
    std::fs::write(&path, &data).unwrap();
    let got = hash_file(&path).unwrap();
    let mut one_shot = Sha256::new();
    one_shot.update(&data);
    let want: [u8; 32] = one_shot.finalize().into();
    assert_eq!(got, want);
}

#[test]
fn a_directory_is_refused_not_sent() {
    // R-2B-3：文件夹不给传输，明确拒绝；不存在的路径原样报 NotFound。
    // （16 GiB + 1 B 的上界边界无法在本机建真实文件验证，钉在
    // source.rs 的单元测试里：plan_transfer 与它共用同一个私有检查。）
    let dir = tempdir().unwrap();
    let err = plan_transfer(dir.path(), [0u8; 16]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    let missing = dir.path().join("missing.bin");
    let err = plan_transfer(&missing, [0u8; 16]).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound);
}

#[tokio::test]
async fn each_stream_sends_its_own_stride() {
    // 4 条流 × 1 MiB 文件 × 256 KiB 块：每条流单独跑 send_stream_into
    // （start_offset = 0，即普通游走本身），收集 (offset, bytes)，按偏移
    // 拼回原文件必须逐字节相等；cancelled 置真时下一条流立刻回错。
    let dir = tempdir().unwrap();
    let path = dir.path().join("f.bin");
    let data: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
    std::fs::write(&path, &data).unwrap();
    let m = source_meta(data.len() as u64);
    let (_paused_tx, paused_rx) = watch::channel(false);
    let (cancelled_tx, cancelled_rx) = watch::channel(false);

    let mut pieces: Vec<(u64, Vec<u8>)> = Vec::new();
    for stream_index in 0..FILE_STREAMS {
        let mut collected: Vec<(u64, Vec<u8>)> = Vec::new();
        let sent = send_stream_into(
            &path,
            &m,
            stream_index,
            0,
            paused_rx.clone(),
            cancelled_rx.clone(),
            async |offset: u64, bytes: &[u8]| {
                collected.push((offset, bytes.to_vec()));
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(
            sent as usize,
            collected.iter().map(|(_, b)| b.len()).sum::<usize>(),
            "the returned count is the emitted bytes"
        );
        pieces.extend(collected);
    }

    let mut rebuilt = vec![0u8; data.len()];
    for (offset, bytes) in &pieces {
        let start = *offset as usize;
        rebuilt[start..start + bytes.len()].copy_from_slice(bytes);
    }
    assert_eq!(rebuilt, data, "four strides must tile the whole file");

    // cancelled 置真：下一条流在开文件与读盘之前立刻回错。
    cancelled_tx.send_modify(|v| *v = true);
    let started = std::time::Instant::now();
    let err = send_stream(&path, &m, 0, 0, paused_rx, cancelled_rx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cancelled"), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancel must take effect immediately"
    );
}

#[tokio::test]
async fn a_resume_emits_from_the_stride_boundary_below_the_offset() {
    // start_offset 落在 s1 的块 [256K, 512K) 内部：完全低于它的块
    // （s0 的 [0,256K)）整块跳过，跨越 start_offset 的块从它的边界
    // （下取整到步长网格，绝不在块中段发明新边界）整块重发；
    // 返回值只数真正发出的字节。
    let dir = tempdir().unwrap();
    let path = dir.path().join("r.bin");
    let total = 1024 * 1024 + 137; // s0 有两个块，其余各一个
    let data: Vec<u8> = (0..total).map(|i| (i % 199) as u8).collect();
    std::fs::write(&path, &data).unwrap();
    let m = source_meta(total as u64);
    let (_paused_tx, paused_rx) = watch::channel(false);
    let (_cancelled_tx, cancelled_rx) = watch::channel(false);

    let start = 400 * 1024;
    let mut pieces: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut sent_total = 0u64;
    for stream_index in 0..FILE_STREAMS {
        let mut collected: Vec<(u64, Vec<u8>)> = Vec::new();
        let sent = send_stream_into(
            &path,
            &m,
            stream_index,
            start,
            paused_rx.clone(),
            cancelled_rx.clone(),
            async |offset: u64, bytes: &[u8]| {
                collected.push((offset, bytes.to_vec()));
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(
            sent as usize,
            collected.iter().map(|(_, b)| b.len()).sum::<usize>(),
            "the returned count is the emitted bytes"
        );
        pieces.extend(collected);
        sent_total += sent;
    }

    // 每条流的 (offset, 长度)：s0 只剩第二个块，s1 从它的边界 256K
    // 整块重发，s2、s3 原样。
    let lens: Vec<(u64, usize)> = pieces.iter().map(|(o, b)| (*o, b.len())).collect();
    assert_eq!(
        lens,
        vec![
            (1024 * 1024, 137),
            (256 * 1024, 256 * 1024),
            (512 * 1024, 256 * 1024),
            (768 * 1024, 256 * 1024),
        ]
    );
    assert_eq!(sent_total as usize, total - 256 * 1024);

    let mut rebuilt = vec![0u8; total];
    for (offset, bytes) in &pieces {
        let at = *offset as usize;
        rebuilt[at..at + bytes.len()].copy_from_slice(bytes);
    }
    assert_eq!(&rebuilt[256 * 1024..], &data[256 * 1024..]);
}

#[tokio::test]
async fn a_resume_at_the_size_emits_nothing_and_above_is_an_error() {
    // start_offset == size：合法，什么都不发，Ok(0)；start_offset > size：
    // 类型化 InvalidData，绝不回绕。
    let dir = tempdir().unwrap();
    let path = dir.path().join("edge.bin");
    let data = vec![5u8; 4096];
    std::fs::write(&path, &data).unwrap();
    let m = source_meta(data.len() as u64);
    let (_paused_tx, paused_rx) = watch::channel(false);
    let (_cancelled_tx, cancelled_rx) = watch::channel(false);

    let mut nothing: Vec<(u64, Vec<u8>)> = Vec::new();
    let sent = send_stream_into(
        &path,
        &m,
        0,
        data.len() as u64,
        paused_rx.clone(),
        cancelled_rx.clone(),
        async |offset: u64, bytes: &[u8]| {
            nothing.push((offset, bytes.to_vec()));
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(sent, 0);
    assert!(nothing.is_empty(), "nothing is emitted at the size");

    let err = send_stream(&path, &m, 0, data.len() as u64 + 1, paused_rx, cancelled_rx)
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);
}

#[tokio::test]
async fn pause_holds_the_stream_until_resumed() {
    // 一开始就暂停：2 s 内不得完成（暂停失效时这点读盘毫秒级就完）；
    // 放开后正常跑完，字节数正确。
    let dir = tempdir().unwrap();
    let path = dir.path().join("p.bin");
    let data: Vec<u8> = (0..256 * 1024).map(|i| (i % 7) as u8).collect();
    std::fs::write(&path, &data).unwrap();
    let m = source_meta(data.len() as u64);
    let (paused_tx, paused_rx) = watch::channel(true);
    let (_cancelled_tx, cancelled_rx) = watch::channel(false);
    let (done_tx, mut done_rx) = tokio::sync::mpsc::channel(1);

    tokio::spawn(async move {
        let sent = send_stream(&path, &m, 0, 0, paused_rx, cancelled_rx).await;
        let _ = done_tx.send(sent).await;
    });
    let held = tokio::time::timeout(Duration::from_secs(2), done_rx.recv()).await;
    assert!(held.is_err(), "the stream must stay paused");
    paused_tx.send_modify(|v| *v = false);
    let sent = tokio::time::timeout(Duration::from_secs(10), done_rx.recv())
        .await
        .expect("resume must let the stream finish")
        .expect("the stream task must report back")
        .expect("the send must succeed");
    assert_eq!(sent, data.len() as u64);
}

#[test]
fn list_dir_never_panics_and_sorts_dirs_first() {
    // 缺失的路径：error 非空、entries 空，绝不 panic。
    let listing = list_dir(Path::new("Z:\\definitely\\missing"));
    assert!(!listing.error.is_empty() && listing.entries.is_empty());

    // 真目录：子目录排前、名字升序（字节序）、目录 size == 0、is_dir 正确。
    let dir = tempdir().unwrap();
    std::fs::create_dir(dir.path().join("b_dir")).unwrap();
    std::fs::create_dir(dir.path().join("a_dir")).unwrap();
    std::fs::write(dir.path().join("c.txt"), b"x").unwrap();
    std::fs::write(dir.path().join("a.txt"), b"yy").unwrap();
    std::fs::write(dir.path().join("中文名.txt"), b"z").unwrap();
    let listing = list_dir(dir.path());
    assert!(listing.error.is_empty());
    let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a_dir", "b_dir", "a.txt", "c.txt", "中文名.txt"]);
    let first = &listing.entries[0];
    assert!(first.is_dir && first.size == 0 && first.modified_ms > 0);
    let file = listing.entries.iter().find(|e| e.name == "a.txt").unwrap();
    assert!(!file.is_dir && file.size == 2);
    assert_eq!(listing.path, dir.path().to_string_lossy().into_owned());

    // 中文名与超过 FILE_LIST_MAX_ENTRIES 的条目数：截断到常量、truncated
    // 置真、排序在前的中文名原样保留。
    let big = tempdir().unwrap();
    std::fs::write(big.path().join("0000-中文目录.txt"), b"x").unwrap();
    for i in 0..300 {
        std::fs::write(big.path().join(format!("f{i:04}.txt")), b"x").unwrap();
    }
    let listing = list_dir(big.path());
    assert_eq!(listing.entries.len(), FILE_LIST_MAX_ENTRIES);
    assert!(listing.truncated);
    assert_eq!(listing.entries[0].name, "0000-中文目录.txt");
}

#[test]
fn make_dir_creates_and_reports() {
    // 新建成功；再建一次报 AlreadyExists。
    let dir = tempdir().unwrap();
    let new_dir = dir.path().join("新建文件夹");
    make_dir(&new_dir).unwrap();
    assert!(new_dir.is_dir());
    let err = make_dir(&new_dir).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
}

#[cfg(windows)]
#[test]
fn a_file_locked_by_another_process_is_an_error_not_a_short_read() {
    // share_mode(0) 模拟另一个进程独占握着文件：整读哈希与传输计划都以
    // 共享冲突（ERROR_SHARING_VIOLATION）失败，绝不当成短读或完成。
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempdir().unwrap();
    let path = dir.path().join("locked.bin");
    std::fs::write(&path, b"secret bytes").unwrap();
    let _guard = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let err = hash_file(&path).unwrap_err();
    // 共享冲突的原始码是 32（ERROR_SHARING_VIOLATION）；本工具链把它映射成
    // Uncategorized，所以测试钉原始码这个稳定标记。
    assert_eq!(err.raw_os_error(), Some(32));
    let err = plan_transfer(&path, [0u8; 16]).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(32));
}
