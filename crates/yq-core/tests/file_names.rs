//! 发送侧与目录浏览（Task 3）：整读哈希、传输计划、按流步长的分块读、
//! 目录列举与建目录。接收侧（名字安全、Sink）的测试同住本文件，由并行的
//! Task 2 追加。

use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio::sync::watch;

use yq_core::file::{
    OfferMeta, hash_file, list_dir, make_dir, plan_transfer, send_stream, send_stream_into,
};
use yq_core::protocol::{FILE_CHUNK_LEN, FILE_LIST_MAX_ENTRIES, FILE_STREAMS};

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
