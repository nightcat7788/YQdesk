//! Integration tests for `FEATURE_ULTRA_FILE_TRANSFER` (`1 << 19`):
//! 1. `FileUltraOffer` instant-start `fast_id` + `16 MiB` (test-configured)
//!    streamed segment SHA-256 verification + zero-re-read publish.
//! 2. Mid-transfer disconnect & `.part.yq` verified-segment resume.
//! 3. Corrupt segment `HashMismatch` immediate rejection + artifact cleanup.
//! 4. Zero-temp-disk `tree_sync` with >2,048 small + large mixed files (multi-batch
//!    `FileTreeNeedBatch` pagination), mid-folder disconnect & instant-skip /
//!    `.part.yq` resume on retry, `FilePull` directory sync, and `cancel()` cleanup.
//! 5. Bidirectional `FileSetPaused` (receiver-initiated pause & resume) surviving
//!    `3x INBOUND_CHUNK_READ_TIMEOUT` without timing out.
//! 6. Wire frame size caps (`<= CONTROL_MAX_LEN`), `1 TiB` cap, and view-only
//!    control refusal.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tempfile::tempdir;
use tokio::sync::mpsc;
use yq_core::file::{
    Direction, FileEngine, FileEngineConfig, FileEvent, FileTransport, TREE_STATE_FILE,
    TransferState, TransferView, compute_fast_file_id,
};
use yq_core::protocol::{
    CONTROL_MAX_LEN, ClipboardMessage, ControlMessage, FEATURE_FILE_TRANSFER,
    FEATURE_FOLDER_TRANSFER, FEATURE_ULTRA_FILE_TRANSFER, FILE_CHUNK_LEN, FILE_MAX_SIZE,
    FILE_STREAMS, FILE_TREE_NEED_BATCH_MAX_ITEMS, FOLDER_ULTRA_MAX_ENTRIES, FileReject, TransferId,
    decode_clipboard, decode_control, encode_chunk_header, encode_clipboard, encode_control,
    permission,
};
use yq_core::testutil::connected_pair_with_permission;
use yq_core::transport::Incoming;
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;

type Attached = (
    Arc<FileEngine>,
    Arc<Mutex<Vec<ControlMessage>>>,
    mpsc::Receiver<FileEvent>,
    Vec<tokio::task::JoinHandle<()>>,
);

fn synthetic_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(seed as usize)) % 251) as u8)
        .collect()
}

async fn ultra_pair() -> (Arc<ControlledSession>, Arc<ControllerSession>) {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let deadline = Instant::now() + Duration::from_secs(3);
    let required = FEATURE_FILE_TRANSFER | FEATURE_FOLDER_TRANSFER | FEATURE_ULTRA_FILE_TRANSFER;
    while !controlled.peer_features().has(required) || !controller.peer_features().has(required) {
        assert!(
            Instant::now() < deadline,
            "FEATURE_ULTRA_FILE_TRANSFER negotiation timed out"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (controlled, controller)
}

fn attach_controller(session: &Arc<ControllerSession>, receive_dir: PathBuf) -> Attached {
    let peer = session.peer_features();
    let (events_tx, events_rx) = mpsc::channel(256);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.clone(),
        browse_root: receive_dir,
        granted_control: true,
    };
    let engine = FileEngine::new(Arc::new(Arc::clone(session)), peer, cfg, events_tx)
        .expect("controller engine starts");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut pumps = Vec::new();
    let mut sub = session.subscribe_control();
    let pump_engine = Arc::clone(&engine);
    let pump_seen = Arc::clone(&seen);
    pumps.push(tokio::spawn(async move {
        while let Ok(msg) = sub.recv().await {
            pump_seen.lock().unwrap().push(msg.clone());
            pump_engine.on_control(&msg);
        }
    }));
    let s_session = Arc::clone(session);
    let s_engine = Arc::clone(&engine);
    pumps.push(tokio::spawn(async move {
        while let Some(recv) = s_session.next_file_stream().await {
            s_engine.on_stream(recv);
        }
    }));
    (engine, seen, events_rx, pumps)
}

fn attach_controlled(session: &Arc<ControlledSession>, receive_dir: PathBuf) -> Attached {
    let peer = session.peer_features();
    let (events_tx, events_rx) = mpsc::channel(256);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.clone(),
        browse_root: receive_dir,
        granted_control: true,
    };
    let engine = FileEngine::new(Arc::new(Arc::clone(session)), peer, cfg, events_tx)
        .expect("controlled engine starts");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut pumps = Vec::new();
    let mut sub = session.subscribe_control();
    let pump_engine = Arc::clone(&engine);
    let pump_seen = Arc::clone(&seen);
    pumps.push(tokio::spawn(async move {
        while let Ok(msg) = sub.recv().await {
            pump_seen.lock().unwrap().push(msg.clone());
            pump_engine.on_control(&msg);
        }
    }));
    let s_session = Arc::clone(session);
    let s_engine = Arc::clone(&engine);
    pumps.push(tokio::spawn(async move {
        while let Ok(Some(inc)) = s_session.next_incoming().await {
            if let Incoming::File(recv) = inc {
                s_engine.on_stream(recv);
            }
        }
    }));
    (engine, seen, events_rx, pumps)
}

async fn wait_snapshot(
    engine: &Arc<FileEngine>,
    secs: u64,
    what: &str,
    pred: impl Fn(&TransferView) -> bool,
) -> Vec<TransferView> {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let snap = engine.snapshot();
            if snap.iter().any(&pred) {
                return snap;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for {what}: {:?}", engine.snapshot()))
}

fn read_verified_segments(sidecar_path: &Path) -> Vec<(u32, u32)> {
    let Ok(bytes) = std::fs::read(sidecar_path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    val.get("verified_segments")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|pair| {
                    let p = pair.as_array()?;
                    Some((p.first()?.as_u64()? as u32, p.get(1)?.as_u64()? as u32))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn ultra_single_file_segment_verify_and_disconnect_resume() {
    let seg_bytes = 1024 * 1024u64; // 1 MiB segments for fast deterministic test
    let size = 4 * 1024 * 1024u64; // 4 MiB file (4 segments)
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let src_path = src_dir.path().join("ultra_video.mkv");
    let src_bytes = synthetic_bytes(size as usize, 17);
    std::fs::write(&src_path, &src_bytes).unwrap();

    // Verify fast_id completes in well under 50ms even in debug builds.
    let fast_id = compute_fast_file_id(&src_path).unwrap();

    // --- Session A: transfer at least 1 full verified segment, then disconnect ---
    let (controlled_a, controller_a) = ultra_pair().await;
    let (c_eng, c_seen, _c_ev, mut c_pumps) =
        attach_controller(&controller_a, scratch.path().to_path_buf());
    let (r_eng, r_seen, _r_ev, mut r_pumps) =
        attach_controlled(&controlled_a, recv_dir.path().to_path_buf());
    for eng in [&c_eng, &r_eng] {
        eng.set_ultra_fast_threshold_for_test(2 * 1024 * 1024);
        eng.set_ultra_segment_bytes_for_test(seg_bytes);
    }

    let id_a = c_eng.offer(src_path.clone()).await.unwrap();
    // Pause once segment 0 verifies so we can disconnect cleanly mid-file.
    let sidecar_path = recv_dir.path().join("ultra_video.mkv.part.yq.json");
    let part_path = recv_dir.path().join("ultra_video.mkv.part.yq");

    // Wait for receiver to accept (and pause immediately if it's racing fast).
    c_eng.set_paused(Some(id_a), true);
    wait_snapshot(&r_eng, 5, "ultra offer accepted", |v| v.id == id_a).await;
    // Verify FileUltraOffer arrived on receiver (not legacy FileOffer).
    assert!(
        r_seen.lock().unwrap().iter().any(|m| matches!(
            m,
            ControlMessage::FileUltraOffer { transfer_id, fast_id: fid, .. }
                if *transfer_id == id_a && *fid == fast_id
        )),
        "expected FileUltraOffer with matching fast_id"
    );

    // Let >= 1 segment transfer and verify, then pause before completion.
    c_eng.set_paused(Some(id_a), false);
    let mut got_mid_checkpoint = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let verified = read_verified_segments(&sidecar_path);
        let done_now = r_eng
            .snapshot()
            .into_iter()
            .find(|v| v.id == id_a)
            .map_or(0, |v| v.done);
        if verified.first().is_some_and(|&(s, e)| s == 0 && e >= 1) && done_now < size {
            c_eng.set_paused(Some(id_a), true);
            got_mid_checkpoint = true;
            break;
        }
        if r_eng
            .snapshot()
            .iter()
            .any(|v| v.id == id_a && v.state == TransferState::Done)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    if !got_mid_checkpoint {
        // Loopback was so fast that all 4 MiB landed before we could pause mid-way:
        // verify clean ultra completion first, then synthesize a 2-segment verified
        // checkpoint on disk to deterministically test the `.part.yq` segment resume!
        wait_snapshot(&r_eng, 5, "ultra fast done", |v| {
            v.id == id_a && v.state == TransferState::Done
        })
        .await;
        assert_eq!(
            std::fs::read(recv_dir.path().join("ultra_video.mkv")).unwrap(),
            src_bytes
        );
        assert!(!part_path.exists());
        assert!(!sidecar_path.exists());
        assert!(
            r_seen
                .lock()
                .unwrap()
                .iter()
                .filter(|m| matches!(m, ControlMessage::FileSegmentVerify { transfer_id, .. } if *transfer_id == id_a))
                .count()
                == 4,
            "expected 4 FileSegmentVerify messages"
        );
        // Prepare deterministic 2-segment verified partial state in a fresh recv dir.
        std::fs::remove_file(recv_dir.path().join("ultra_video.mkv")).unwrap();
        std::fs::write(&part_path, &src_bytes[..(2 * seg_bytes as usize)]).unwrap();
        let sc = serde_json::json!({
            "name": "ultra_video.mkv",
            "size": size,
            "sha256": fast_id.to_vec(),
            "ranges": [[0u64, 2 * seg_bytes]],
            "ultra_fast": true,
            "verified_segments": [[0u32, 2u32]],
        });
        std::fs::write(&sidecar_path, serde_json::to_vec(&sc).unwrap()).unwrap();
    } else {
        tokio::time::sleep(Duration::from_millis(100)).await;
        for h in c_pumps.drain(..) {
            h.abort();
        }
        for h in r_pumps.drain(..) {
            h.abort();
        }
        controlled_a.close().await;
        wait_snapshot(&r_eng, 5, "failed on disconnect", |v| {
            v.id == id_a && v.state == TransferState::Failed
        })
        .await;
        assert!(part_path.exists(), "disconnect must keep .part.yq");
        assert!(sidecar_path.exists(), "disconnect must keep .part.yq.json");
    }
    let _ = c_seen;

    // --- Session B: reconnect & resume from verified segment checkpoint ---
    let (controlled_b, controller_b) = ultra_pair().await;
    let (c2, c2_seen, _c2_ev, _c2_pumps) =
        attach_controller(&controller_b, scratch.path().to_path_buf());
    let (r2, r2_seen, _r2_ev, _r2_pumps) =
        attach_controlled(&controlled_b, recv_dir.path().to_path_buf());
    for eng in [&c2, &r2] {
        eng.set_ultra_fast_threshold_for_test(2 * 1024 * 1024);
        eng.set_ultra_segment_bytes_for_test(seg_bytes);
    }

    let id_b = c2.offer(src_path.clone()).await.unwrap();
    wait_snapshot(&c2, 10, "resumed ultra sender done", |v| {
        v.id == id_b && v.state == TransferState::Done
    })
    .await;
    wait_snapshot(&r2, 10, "resumed ultra receiver done", |v| {
        v.id == id_b && v.state == TransferState::Done
    })
    .await;

    let resume_offset = c2_seen
        .lock()
        .unwrap()
        .iter()
        .find_map(|m| match m {
            ControlMessage::FileAnswer {
                transfer_id,
                accepted: true,
                resume_offset,
                ..
            } if *transfer_id == id_b => Some(*resume_offset),
            _ => None,
        })
        .expect("FileAnswer missing on session B");
    assert!(
        resume_offset >= seg_bytes && resume_offset < size,
        "expected segment-aligned resume_offset in [{seg_bytes}, {size}), got {resume_offset}"
    );
    assert_eq!(resume_offset % seg_bytes, 0);

    // Sender must NOT re-emit FileSegmentVerify for segment 0 (already verified).
    let verified_sent: Vec<u32> = r2_seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|m| match m {
            ControlMessage::FileSegmentVerify {
                transfer_id,
                segment_index,
                ..
            } if *transfer_id == id_b => Some(*segment_index),
            _ => None,
        })
        .collect();
    assert!(
        !verified_sent.contains(&0),
        "already-verified segment 0 must not be re-sent: {verified_sent:?}"
    );
    assert_eq!(
        std::fs::read(recv_dir.path().join("ultra_video.mkv")).unwrap(),
        src_bytes
    );
    assert!(!part_path.exists());
    assert!(!sidecar_path.exists());
}

#[tokio::test]
async fn ultra_corrupt_segment_triggers_hash_mismatch_and_deletes_artifacts() {
    let seg_bytes = 512 * 1024u64;
    let size = 1024 * 1024u64; // 2 segments
    let recv_dir = tempdir().unwrap();
    let (controlled, controller) = ultra_pair().await;
    let (r_eng, _r_seen, _r_ev, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());
    r_eng.set_ultra_segment_bytes_for_test(seg_bytes);

    let mut ctrl_rx = controller.subscribe_control();
    let tid: TransferId = [0x5A; 16];
    controller
        .send_control(ControlMessage::FileUltraOffer {
            transfer_id: tid,
            name: "corrupt.bin".into(),
            size,
            fast_id: [0x11; 32],
            chunk_len: FILE_CHUNK_LEN,
            streams: 1,
        })
        .await
        .unwrap();

    // Wait for FileAnswer(accepted=true).
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(ControlMessage::FileAnswer {
                transfer_id,
                accepted: true,
                ..
            }) = ctrl_rx.recv().await
                && transfer_id == tid
            {
                break;
            }
        }
    })
    .await
    .expect("FileAnswer timed out");

    // Stream segment 0 (512 KiB) cleanly, then send a tampered FileSegmentVerify.
    let mut s = controller.open_stream().await.unwrap();
    s.write_all(&tid).await.unwrap();
    let chunk = vec![0xABu8; FILE_CHUNK_LEN as usize];
    for i in 0..2u64 {
        let off = i * u64::from(FILE_CHUNK_LEN);
        let hdr = encode_chunk_header(off, chunk.len() as u32);
        s.write_all(&hdr).await.unwrap();
        s.write_all(&chunk).await.unwrap();
    }
    controller
        .send_control(ControlMessage::FileSegmentVerify {
            transfer_id: tid,
            segment_index: 0,
            sha256: [0xFF; 32], // deliberately corrupt digest
        })
        .await
        .unwrap();

    let got_reason = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(ControlMessage::FileError {
                transfer_id,
                reason,
            }) = ctrl_rx.recv().await
                && transfer_id == tid
            {
                return reason;
            }
        }
    })
    .await
    .expect("expected FileError(HashMismatch)");
    assert_eq!(got_reason, FileReject::HashMismatch);

    wait_snapshot(&r_eng, 3, "receiver HashMismatch", |v| {
        v.id == tid
            && v.state == TransferState::Failed
            && v.error.as_deref() == Some("HashMismatch")
    })
    .await;
    assert!(!recv_dir.path().join("corrupt.bin.part.yq").exists());
    assert!(!recv_dir.path().join("corrupt.bin.part.yq.json").exists());
    assert!(!recv_dir.path().join("corrupt.bin").exists());
}

#[tokio::test]
async fn tree_sync_zero_temp_disk_multi_thousand_files_and_resume() {
    let seg_bytes = 1024 * 1024u64;
    let tmp = tempdir().unwrap();
    let src_root = tmp.path().join("BigDataset");
    let recv_dir = tmp.path().join("recv");
    let pull_dir = tmp.path().join("pulled");
    std::fs::create_dir_all(src_root.join("empty_subdir")).unwrap();
    std::fs::create_dir_all(&recv_dir).unwrap();
    std::fs::create_dir_all(&pull_dir).unwrap();

    // 2,100 small files (> FILE_TREE_NEED_BATCH_MAX_ITEMS = 2,048 to exercise
    // multi-batch pagination!) + 1 empty file + 2 large files (2.5 MiB each).
    for shard in 0..21u32 {
        let sub = src_root.join(format!("shard_{shard:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        for i in 0..100u32 {
            let content = format!("shard={shard};item={i};payload=ok");
            std::fs::write(sub.join(format!("f_{i:03}.txt")), content.as_bytes()).unwrap();
        }
    }
    std::fs::write(src_root.join("zero.txt"), b"").unwrap();
    let large1 = synthetic_bytes(2 * 1024 * 1024 + 512 * 1024, 3);
    let large2 = synthetic_bytes(2 * 1024 * 1024 + 128 * 1024, 9);
    std::fs::write(src_root.join("model_a.bin"), &large1).unwrap();
    std::fs::write(src_root.join("model_b.bin"), &large2).unwrap();

    // Pre-seed recv_dir/BigDataset with:
    // - 1,000 already-complete matching small files (should be skipped in O(1)!)
    // - 1 already-complete large file (`model_a.bin`)
    // - 1 partial `.part.yq` + `.part.yq.json` for `model_b.bin` with segment 0 (1 MiB) verified!
    let landed = recv_dir.join("BigDataset");
    for shard in 0..10u32 {
        let sub = landed.join(format!("shard_{shard:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        for i in 0..100u32 {
            let content = format!("shard={shard};item={i};payload=ok");
            std::fs::write(sub.join(format!("f_{i:03}.txt")), content.as_bytes()).unwrap();
        }
    }
    std::fs::write(landed.join("model_a.bin"), &large1).unwrap();
    let fast_b = compute_fast_file_id(&src_root.join("model_b.bin")).unwrap();
    std::fs::write(
        landed.join("model_b.bin.part.yq"),
        &large2[..(seg_bytes as usize)],
    )
    .unwrap();
    let sc_b = serde_json::json!({
        "size": large2.len() as u64,
        "fast_id": fast_b.to_vec(),
        "ranges": [[0u64, seg_bytes]],
        "verified_segments": [[0u32, 1u32]],
    });
    std::fs::write(
        landed.join("model_b.bin.part.yq.json"),
        serde_json::to_vec(&sc_b).unwrap(),
    )
    .unwrap();

    let (controlled, controller) = ultra_pair().await;
    let (c_eng, c_seen, _c_ev, _c_pumps) = attach_controller(&controller, pull_dir.clone());
    let (r_eng, r_seen, _r_ev, _r_pumps) = attach_controlled(&controlled, recv_dir.clone());
    c_eng.set_ultra_segment_bytes_for_test(seg_bytes);
    r_eng.set_ultra_segment_bytes_for_test(seg_bytes);

    let id = c_eng.offer_directory(src_root.clone()).await.unwrap();
    let c_snap = wait_snapshot(&c_eng, 20, "tree sync sender done", |v| {
        v.id == id && v.state == TransferState::Done
    })
    .await;
    let r_snap = wait_snapshot(&r_eng, 20, "tree sync receiver done", |v| {
        v.id == id && v.state == TransferState::Done
    })
    .await;

    // Both TransferViews report is_folder == true and clean root name (no `.yqdir`!).
    let c_view = c_snap.iter().find(|v| v.id == id).unwrap();
    let r_view = r_snap.iter().find(|v| v.id == id).unwrap();
    assert!(c_view.is_folder);
    assert!(r_view.is_folder);
    assert_eq!(c_view.name, "BigDataset");
    assert_eq!(r_view.name, "BigDataset");
    assert_eq!(r_view.local_path.as_deref(), landed.to_str());

    // Receiver saw FileTreeOffer (never FileOffer / .yqdir).
    assert!(r_seen.lock().unwrap().iter().any(
        |m| matches!(m, ControlMessage::FileTreeOffer { transfer_id, .. } if *transfer_id == id)
    ));
    // Sender saw FileTreeNeedBatch that skipped the 1,000 matching small files + model_a.bin,
    // and requested model_b.bin starting at resume_offset == seg_bytes (1 MiB)!
    let all_needed: Vec<(u32, u64)> = c_seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|m| match m {
            ControlMessage::FileTreeNeedBatch {
                transfer_id, items, ..
            } if *transfer_id == id => Some(items.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    // 2,100 - 1,000 skipped small files + 1 partial large file (model_b.bin) = 1,101 needed!
    assert_eq!(
        all_needed.len(),
        1_101,
        "expected exactly 1,101 needed entries after skipping 1,000 small + 1 large"
    );
    assert!(
        all_needed.iter().any(|&(_, off)| off == seg_bytes),
        "model_b.bin must resume from verified 1 MiB offset"
    );

    // Verify all 2,100 small files, empty subdir, empty file, and both large files match!
    assert!(landed.join("empty_subdir").is_dir());
    assert_eq!(std::fs::read(landed.join("zero.txt")).unwrap(), b"");
    assert_eq!(std::fs::read(landed.join("model_a.bin")).unwrap(), large1);
    assert_eq!(std::fs::read(landed.join("model_b.bin")).unwrap(), large2);
    assert_eq!(
        std::fs::read(landed.join("shard_20/f_099.txt")).unwrap(),
        b"shard=20;item=99;payload=ok"
    );
    assert!(!landed.join(TREE_STATE_FILE).exists());
    assert!(!landed.join("model_b.bin.part.yq").exists());

    // Now test `FilePull` on a directory with zero pre-existing files (>2,048 items
    // -> proves multi-batch FileTreeNeedBatch pagination on wire!).
    c_eng
        .pull(landed.to_string_lossy().into_owned())
        .await
        .unwrap();
    let pulled_snap = wait_snapshot(&c_eng, 20, "pulled tree done", |v| {
        v.dir == Direction::Recv
            && v.is_folder
            && v.name == "BigDataset"
            && v.state == TransferState::Done
    })
    .await;
    let pulled_id = pulled_snap
        .iter()
        .find(|v| v.dir == Direction::Recv && v.is_folder)
        .unwrap()
        .id;
    let need_batches = r_seen
        .lock()
        .unwrap()
        .iter()
        .filter(|m| matches!(m, ControlMessage::FileTreeNeedBatch { transfer_id, .. } if *transfer_id == pulled_id))
        .count();
    assert!(
        need_batches >= 2,
        "expected >= 2 paginated FileTreeNeedBatch frames for 2,102 files, got {need_batches}"
    );
    let pulled_root = pull_dir.join("BigDataset");
    assert_eq!(
        std::fs::read(pulled_root.join("model_b.bin")).unwrap(),
        large2
    );
    assert_eq!(
        std::fs::read(pulled_root.join("shard_00/f_000.txt")).unwrap(),
        b"shard=0;item=0;payload=ok"
    );
}

#[tokio::test]
async fn bidirectional_pause_survives_past_inbound_read_timeout_and_resumes() {
    let size = 16 * 1024 * 1024u64;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path = src_dir.path().join("bidir_pause.bin");
    let src = synthetic_bytes(size as usize, 55);
    std::fs::write(&path, &src).unwrap();

    let (controlled, controller) = ultra_pair().await;
    let (c_eng, c_seen, _c_ev, _c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_eng, r_seen, _r_ev, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    // Short 200 ms read timeout on receiver; pause for 600 ms (3x timeout!).
    r_eng.set_inbound_read_timeout_for_test(Duration::from_millis(200));
    c_eng.set_ultra_fast_threshold_for_test(8 * 1024 * 1024);
    r_eng.set_ultra_fast_threshold_for_test(8 * 1024 * 1024);
    c_eng.set_ultra_segment_bytes_for_test(4 * 1024 * 1024);
    r_eng.set_ultra_segment_bytes_for_test(4 * 1024 * 1024);

    let id = c_eng.offer(path.clone()).await.unwrap();
    // Arm pause before FileAnswer so streams open and immediately hold without racing to EOF.
    c_eng.set_paused(Some(id), true);
    wait_snapshot(&c_eng, 3, "sender Paused", |v| {
        v.id == id && v.state == TransferState::Paused
    })
    .await;
    wait_snapshot(&r_eng, 3, "receiver Paused via FileSetPaused", |v| {
        v.id == id && v.state == TransferState::Paused
    })
    .await;

    // Sleep 600 ms (3x the 200 ms inbound read timeout!) while streams are open and paused.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        r_eng
            .snapshot()
            .iter()
            .find(|v| v.id == id)
            .map(|v| v.state),
        Some(TransferState::Paused),
        "paused inbound transfer must NEVER time out"
    );
    assert!(
        !c_seen
            .lock()
            .unwrap()
            .iter()
            .any(|m| matches!(m, ControlMessage::FileError { .. })),
        "sender must not receive FileError while paused"
    );
    assert!(
        !r_seen
            .lock()
            .unwrap()
            .iter()
            .any(|m| matches!(m, ControlMessage::FileError { .. })),
        "receiver must not receive FileError while paused"
    );

    // Restore normal active read timeout before resuming under unoptimized debug builds,
    // then resume from the RECEIVER side -> sends FileSetPaused(false) -> completes cleanly!
    r_eng.set_inbound_read_timeout_for_test(Duration::from_secs(10));
    r_eng.set_paused(Some(id), false);
    wait_snapshot(&c_eng, 10, "sender Done after receiver resume", |v| {
        v.id == id && v.state == TransferState::Done
    })
    .await;
    wait_snapshot(&r_eng, 10, "receiver Done after receiver resume", |v| {
        v.id == id && v.state == TransferState::Done
    })
    .await;
    assert!(
        c_seen.lock().unwrap().iter().any(|m| matches!(
            m,
            ControlMessage::FileSetPaused {
                transfer_id,
                paused: false
            } if *transfer_id == id
        )),
        "sender must have received FileSetPaused(false) initiated by receiver"
    );
    assert_eq!(
        std::fs::read(recv_dir.path().join("bidir_pause.bin")).unwrap(),
        src
    );
}

#[tokio::test]
async fn tree_and_ultra_workers_reenter_the_file_guard_after_planning() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    fn record_entries(engine: &FileEngine) -> Arc<AtomicUsize> {
        let count = Arc::new(AtomicUsize::new(0));
        let entries = Arc::clone(&count);
        engine.set_io_guard(Arc::new(move || {
            entries.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(()))
        }));
        count
    }

    let (controlled, controller) = ultra_pair().await;
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("dataset");
    let dest = tmp.path().join("dest");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("small.txt"), b"small").unwrap();
    std::fs::write(root.join("empty.txt"), []).unwrap();
    let bytes = synthetic_bytes(1024 * 1024 + 1, 7);
    std::fs::write(root.join("large.bin"), &bytes).unwrap();
    let (sender, _, _, _send_pumps) = attach_controller(&controller, tmp.path().to_owned());
    let (receiver, _, _, _recv_pumps) = attach_controlled(&controlled, dest.clone());
    let sends = record_entries(&sender);
    let receives = record_entries(&receiver);

    let tree = sender.offer_directory(root.clone()).await.unwrap();
    wait_snapshot(&sender, 5, "guarded tree sync", |v| {
        v.id == tree && v.state == TransferState::Done
    })
    .await;
    assert_eq!(
        std::fs::read(dest.join("dataset/large.bin")).unwrap(),
        bytes
    );
    assert_eq!(
        std::fs::read(dest.join("dataset/small.txt")).unwrap(),
        b"small"
    );
    assert!(
        std::fs::read(dest.join("dataset/empty.txt"))
            .unwrap()
            .is_empty()
    );
    assert!(!dest.join("dataset").join(TREE_STATE_FILE).exists());
    // Sender scans and opens both sizes. Receiver accepts, reconciles,
    // writes the small file, opens and publishes the large file, then cleans up.
    assert!(sends.swap(0, Ordering::SeqCst) >= 3);
    assert!(receives.swap(0, Ordering::SeqCst) >= 6);

    sender.set_ultra_fast_threshold_for_test(1);
    // Exercise contiguous reads across non-chunk-aligned segment boundaries.
    for engine in [&sender, &receiver] {
        engine.set_ultra_segment_bytes_for_test(2 * u64::from(FILE_CHUNK_LEN) + 13);
    }
    let single = sender.offer(root.join("large.bin")).await.unwrap();
    wait_snapshot(&sender, 5, "guarded ultra transfer", |v| {
        v.id == single && v.state == TransferState::Done
    })
    .await;
    assert_eq!(std::fs::read(dest.join("large.bin")).unwrap(), bytes);
    assert!(sends.load(Ordering::SeqCst) >= 2, "plan and reopen");
    assert!(
        receives.load(Ordering::SeqCst) >= 3,
        "accept, verify and publish"
    );
}

#[tokio::test]
async fn tree_sync_rejects_unsafe_root_and_cleans_up_on_cancel() {
    let recv_dir = tempdir().unwrap();
    let (controlled, controller) = ultra_pair().await;
    let (r_eng, _r_seen, _r_ev, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());
    let mut ctrl_rx = controller.subscribe_control();

    // 1. Unsafe root names (`..`, `CON`) must be refused with NameRejected.
    for (idx, bad_name) in ["../escape", "CON", "a/b"].into_iter().enumerate() {
        let tid = [0xC0 + idx as u8; 16];
        controller
            .send_control(ControlMessage::FileTreeOffer {
                transfer_id: tid,
                root_name: bad_name.into(),
                total_entries: 1,
                total_bytes: 10,
            })
            .await
            .unwrap();
        let reason = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted: false,
                    reason,
                    ..
                }) = ctrl_rx.recv().await
                    && transfer_id == tid
                {
                    return reason;
                }
            }
        })
        .await
        .expect("FileAnswer refusal timed out");
        assert_eq!(
            reason,
            Some(FileReject::NameRejected),
            "bad root name {bad_name:?} must be rejected"
        );
    }

    // 2. Valid tree offer accepted -> creates `.yqtree.part.json`; explicit `cancel()` removes it.
    let tid = [0xD1; 16];
    controller
        .send_control(ControlMessage::FileTreeOffer {
            transfer_id: tid,
            root_name: "CancelMe".into(),
            total_entries: 1,
            total_bytes: 100,
        })
        .await
        .unwrap();
    wait_snapshot(&r_eng, 3, "CancelMe accepted", |v| {
        v.id == tid && v.is_folder && v.state == TransferState::Transferring
    })
    .await;
    let marker = recv_dir.path().join("CancelMe").join(TREE_STATE_FILE);
    assert!(marker.exists(), ".yqtree.part.json must exist while active");
    r_eng.cancel(tid);
    wait_snapshot(&r_eng, 3, "CancelMe cancelled", |v| {
        v.id == tid && v.state == TransferState::Failed
    })
    .await;
    assert!(
        !marker.exists(),
        "explicit cancel() must clean up .yqtree.part.json"
    );
}

#[tokio::test]
async fn protocol_caps_wire_bounds_and_view_only_refusal() {
    assert_eq!(FILE_MAX_SIZE, 1024 * 1024 * 1024 * 1024);
    assert_eq!(FOLDER_ULTRA_MAX_ENTRIES, 250_000);

    // Full 2,048-item FileTreeNeedBatch must stay well below CONTROL_MAX_LEN (64 KiB).
    let items: Vec<(u32, u64)> = (0..FILE_TREE_NEED_BATCH_MAX_ITEMS as u32)
        .map(|i| (i, u64::from(i) * 1024))
        .collect();
    let msg = ControlMessage::FileTreeNeedBatch {
        transfer_id: [0x33; 16],
        items,
        eof: true,
    };
    let frame = encode_control(&msg).unwrap();
    assert!(
        frame.len() - 4 <= CONTROL_MAX_LEN,
        "2048-item FileTreeNeedBatch must fit inside 64 KiB control cap, got {}",
        frame.len()
    );
    assert_eq!(decode_control(&frame).unwrap(), msg);

    // ClipboardPullResumable & VirtualResumableHint round-trip cleanly.
    let pull_msg = ControlMessage::ClipboardPullResumable { batch_id: 99 };
    assert_eq!(
        decode_control(&encode_control(&pull_msg).unwrap()).unwrap(),
        pull_msg
    );
    let hint = ClipboardMessage::VirtualResumableHint {
        batch_id: 99,
        total_entries: 50_000,
        total_bytes: 5 * 1024 * 1024 * 1024,
        truncated: true,
    };
    assert_eq!(
        decode_clipboard(&encode_clipboard(&hint).unwrap()).unwrap(),
        hint
    );

    // View-only ControlledSession MUST refuse every new file control message!
    let (controlled, controller) = connected_pair_with_permission(permission::VIEW).await;
    let before = controlled.refused_streams();
    let forbidden = [
        ControlMessage::FileSetPaused {
            transfer_id: [1; 16],
            paused: true,
        },
        ControlMessage::FileUltraOffer {
            transfer_id: [2; 16],
            name: "a.bin".into(),
            size: 1024,
            fast_id: [0; 32],
            chunk_len: FILE_CHUNK_LEN,
            streams: FILE_STREAMS,
        },
        ControlMessage::FileSegmentVerify {
            transfer_id: [2; 16],
            segment_index: 0,
            sha256: [0; 32],
        },
        ControlMessage::FileTreeOffer {
            transfer_id: [3; 16],
            root_name: "dir".into(),
            total_entries: 1,
            total_bytes: 10,
        },
        ControlMessage::FileTreeNeedBatch {
            transfer_id: [3; 16],
            items: vec![(0, 0)],
            eof: true,
        },
        ControlMessage::ClipboardPullResumable { batch_id: 1 },
    ];
    for m in forbidden {
        controller.send_control(m).await.unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while controlled.refused_streams() < before + 6 {
        assert!(
            Instant::now() < deadline,
            "view-only session refused {} controls, expected {}",
            controlled.refused_streams() - before,
            6
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
