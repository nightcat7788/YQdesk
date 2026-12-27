//! Security regression tests for `FileEngine` inbound stream limits:
//! - `on_offer` rejects `streams == 0 || streams > FILE_STREAMS`
//! - `run_incoming_stream` immediately rejects extra streams beyond `streams_expected`

use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio::sync::mpsc;
use yq_core::file::{FileEngine, FileEngineConfig, FileTransport, TransferState};
use yq_core::protocol::{
    ControlMessage, FEATURE_FILE_TRANSFER, FILE_CHUNK_LEN, FILE_STREAMS, FileReject,
    encode_chunk_header, permission,
};
use yq_core::testutil::connected_pair_with_permission;
use yq_core::transport::Incoming;
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;

async fn feature_pair() -> (Arc<ControlledSession>, Arc<ControllerSession>) {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    controlled
        .send_control(ControlMessage::Features {
            flags: FEATURE_FILE_TRANSFER,
        })
        .await
        .unwrap();
    controller
        .send_control(ControlMessage::Features {
            flags: FEATURE_FILE_TRANSFER,
        })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if controlled.peer_features().has(FEATURE_FILE_TRANSFER)
            && controller.peer_features().has(FEATURE_FILE_TRANSFER)
        {
            break;
        }
        assert!(Instant::now() < deadline, "feature announcements timed out");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (controlled, controller)
}

#[tokio::test]
async fn on_offer_rejects_streams_above_file_streams_cap() {
    let (controlled, controller) = feature_pair().await;
    let recv_dir = tempdir().unwrap();
    let (ev_tx, _ev_rx) = mpsc::channel(32);
    let engine = FileEngine::new(
        Arc::new(Arc::clone(&controlled)),
        controlled.peer_features(),
        FileEngineConfig {
            receive_dir: recv_dir.path().to_path_buf(),
            browse_root: recv_dir.path().to_path_buf(),
            granted_control: true,
        },
        ev_tx,
    )
    .expect("engine starts");

    let mut ctrl_rx = controlled.subscribe_control();
    let engine_ctrl = Arc::clone(&engine);
    let pump = tokio::spawn(async move {
        while let Ok(msg) = ctrl_rx.recv().await {
            engine_ctrl.on_control(&msg);
        }
    });

    let mut sender_ctrl = controller.subscribe_control();
    let transfer_id = [0x42u8; 16];
    controller
        .send_control(ControlMessage::FileOffer {
            transfer_id,
            name: "too_many_streams.bin".to_owned(),
            size: 16,
            sha256: [0u8; 32],
            chunk_len: FILE_CHUNK_LEN,
            streams: FILE_STREAMS + 1,
        })
        .await
        .unwrap();

    let answer = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match sender_ctrl.recv().await {
                Ok(ControlMessage::FileAnswer {
                    transfer_id: id,
                    accepted,
                    reason,
                    ..
                }) if id == transfer_id => return (accepted, reason),
                Ok(_) => continue,
                Err(e) => panic!("control stream ended: {e}"),
            }
        }
    })
    .await
    .expect("FileAnswer timed out");

    assert!(
        !answer.0,
        "offer with streams > FILE_STREAMS must be rejected"
    );
    assert_eq!(answer.1, Some(FileReject::Incomplete));
    assert!(engine.snapshot().is_empty());

    pump.abort();
}

#[tokio::test]
async fn run_incoming_stream_rejects_extra_streams_beyond_streams_expected() {
    let (controlled, controller) = feature_pair().await;
    let recv_dir = tempdir().unwrap();
    let (ev_tx, _ev_rx) = mpsc::channel(32);
    let engine = FileEngine::new(
        Arc::new(Arc::clone(&controlled)),
        controlled.peer_features(),
        FileEngineConfig {
            receive_dir: recv_dir.path().to_path_buf(),
            browse_root: recv_dir.path().to_path_buf(),
            granted_control: true,
        },
        ev_tx,
    )
    .expect("engine starts");

    let mut ctrl_rx = controlled.subscribe_control();
    let engine_ctrl = Arc::clone(&engine);
    let ctrl_pump = tokio::spawn(async move {
        while let Ok(msg) = ctrl_rx.recv().await {
            engine_ctrl.on_control(&msg);
        }
    });
    let engine_stream = Arc::clone(&engine);
    let controlled_inc = Arc::clone(&controlled);
    let stream_pump = tokio::spawn(async move {
        while let Ok(Some(inc)) = controlled_inc.next_incoming().await {
            if let Incoming::File(recv) = inc {
                engine_stream.on_stream(recv);
            }
        }
    });

    let mut sender_ctrl = controller.subscribe_control();
    let payload = b"hello-single-stream".to_vec();
    let sha256: [u8; 32] = Sha256::digest(&payload).into();
    let transfer_id = [0x99u8; 16];

    // Declare streams = 1.
    controller
        .send_control(ControlMessage::FileOffer {
            transfer_id,
            name: "single_stream.txt".to_owned(),
            size: payload.len() as u64,
            sha256,
            chunk_len: FILE_CHUNK_LEN,
            streams: 1,
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match sender_ctrl.recv().await {
                Ok(ControlMessage::FileAnswer {
                    transfer_id: id,
                    accepted: true,
                    ..
                }) if id == transfer_id => break,
                Ok(_) => continue,
                Err(e) => panic!("control ended: {e}"),
            }
        }
    })
    .await
    .expect("FileAnswer accepted timed out");

    // Open legitimate stream #1 and attach it by writing transfer_id (leave open).
    let mut s1 = controller.open_stream().await.unwrap();
    s1.write_all(&transfer_id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Open an unauthorized extra stream #2 for the same transfer_id (kept open
    // so QUIC delivers STOP_SENDING rather than racing with FIN): the receiver
    // MUST immediately stop/reject it!
    let mut s2 = controller.open_stream().await.unwrap();
    s2.write_all(&transfer_id).await.unwrap();
    let stopped = tokio::time::timeout(Duration::from_secs(2), s2.stopped()).await;
    assert!(
        matches!(stopped, Ok(Ok(Some(_)))),
        "extra stream beyond streams_expected must receive STOP_SENDING: {stopped:?}"
    );

    // Even if another extra stream sends transfer_id + immediate FIN, it must NOT
    // increment `streams_finished` or prematurely fail the active transfer.
    let mut s3 = controller.open_stream().await.unwrap();
    s3.write_all(&transfer_id).await.unwrap();
    s3.finish().unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Transfer must still be alive in Transferring state (extra stream did not finish/fail it).
    let snap = engine.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].state, TransferState::Transferring);

    // Now finish stream #1 cleanly with the actual file bytes -> transfer succeeds!
    let hdr = encode_chunk_header(0, payload.len() as u32);
    s1.write_all(&hdr).await.unwrap();
    s1.write_all(&payload).await.unwrap();
    s1.finish().unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if engine
                .snapshot()
                .iter()
                .any(|v| v.id == transfer_id && v.state == TransferState::Done)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("legitimate stream #1 did not complete");
    assert_eq!(
        std::fs::read(recv_dir.path().join("single_stream.txt")).unwrap(),
        payload
    );

    ctrl_pump.abort();
    stream_pump.abort();
}
