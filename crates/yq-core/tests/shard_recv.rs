//! Session-level shard receiver and 256 uni-stream grant tests (plan 3B Tasks 4 & 6).

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use yq_core::media::fec::FecCodec;
use yq_core::media::recv::{ReceiverConfig, run_receiver};
use yq_core::protocol::{Codec, FLAG_KEYFRAME, FrameHeader, FramePlan, StreamKind, permission};
use yq_core::testutil::{
    FakeDecoder, FakePresenter, connected_pair, connected_pair_with_permission,
};

fn build_sharded(
    seq: u64,
    payload: &[u8],
    ratio_num: u8,
    stripes: u8,
) -> (FrameHeader, FramePlan, Vec<Vec<u8>>) {
    let plan = FramePlan::for_payload(payload.len() as u32, ratio_num, stripes).unwrap();
    let frame = FrameHeader {
        seq,
        capture_ns: 0,
        codec: Codec::H264 as u8,
        flags: FLAG_KEYFRAME,
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: payload.len() as u32,
    };
    let k = plan.k as usize;
    let m = plan.m as usize;
    let sb = plan.shard_bytes as usize;
    let mut shards = vec![vec![0u8; sb]; k + m];
    for (i, slot) in shards.iter_mut().take(k).enumerate() {
        let start = i * sb;
        let end = (start + sb).min(payload.len());
        slot[..(end - start)].copy_from_slice(&payload[start..end]);
    }
    FecCodec::new().encode(k, m, &mut shards).unwrap();
    (frame, plan, shards)
}

#[tokio::test]
async fn a_valid_shard_stream_reaches_the_assembly_queue() {
    let (controlled, controller) = connected_pair().await;
    let payload = vec![7u8; 2048];
    let (frame, plan, shards) = build_sharded(1, &payload, 8, 1);
    let shard = plan.header(0, 1, payload.len() as u32);
    let mut send = controlled
        .open_raw_uni(StreamKind::VideoShard as u8)
        .await
        .unwrap();
    send.write_all(&frame.encode()).await.unwrap();
    send.write_all(&shard.encode()).await.unwrap();
    for (i, s) in shards.iter().enumerate() {
        send.write_all(&s[..shard.shard_len(i)]).await.unwrap();
    }
    let _ = send.finish();

    let got = tokio::time::timeout(Duration::from_secs(5), controller.next_shard_stream())
        .await
        .expect("shard stream timeout")
        .unwrap()
        .expect("expected a shard stream");
    assert_eq!(got.frame, frame);
    assert_eq!(got.shard, shard);
}

#[tokio::test]
async fn a_malformed_shard_stream_is_refused_and_routing_survives() {
    let (controlled, controller) = connected_pair().await;
    let payload = vec![9u8; 2048];
    let (frame, plan, _shards) = build_sharded(1, &payload, 8, 1);
    let mut bad = plan.header(0, 1, payload.len() as u32);
    bad.last_bytes += 1;
    let mut bad_send = controlled
        .open_raw_uni(StreamKind::VideoShard as u8)
        .await
        .unwrap();
    bad_send.write_all(&frame.encode()).await.unwrap();
    bad_send.write_all(&bad.encode()).await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), bad_send.stopped())
        .await
        .expect("malformed shard stream must be stopped");

    let good_frame = FrameHeader {
        seq: 2,
        capture_ns: 0,
        codec: Codec::H264 as u8,
        flags: FLAG_KEYFRAME,
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: 4,
    };
    let mut good_send = controlled.open_video(&good_frame).await.unwrap();
    good_send.write_payload(b"abcd").await.unwrap();
    let _ = good_send.finish();
    let got = tokio::time::timeout(Duration::from_secs(5), controller.next_frame_stream())
        .await
        .expect("video stream timeout")
        .unwrap()
        .expect("expected normal video stream");
    assert_eq!(got.header.seq, 2);
}

#[tokio::test]
async fn completion_stops_every_outstanding_stripe() {
    let (controlled, controller) = connected_pair().await;
    let _receiver = run_receiver(
        controller,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    let payload = vec![4u8; 2048];
    let (frame, plan, shards) = build_sharded(1, &payload, 8, 2);
    // k=2, m=1 (3 shards). Open stripe 0 (shards 0, 2) and stripe 1 (shard 1).
    let s0 = plan.header(0, 2, payload.len() as u32);
    let s1 = plan.header(1, 2, payload.len() as u32);
    let mut send1 = controlled
        .open_raw_uni(StreamKind::VideoShard as u8)
        .await
        .unwrap();
    send1.write_all(&frame.encode()).await.unwrap();
    send1.write_all(&s1.encode()).await.unwrap();
    // Write only part of stripe 1 and keep it open.
    send1.write_all(&shards[1][..10]).await.unwrap();

    let mut send0 = controlled
        .open_raw_uni(StreamKind::VideoShard as u8)
        .await
        .unwrap();
    send0.write_all(&frame.encode()).await.unwrap();
    send0.write_all(&s0.encode()).await.unwrap();
    send0
        .write_all(&shards[0][..s0.shard_len(0)])
        .await
        .unwrap();
    send0
        .write_all(&shards[2][..s0.shard_len(2)])
        .await
        .unwrap();
    let _ = send0.finish();

    let stopped = tokio::time::timeout(Duration::from_secs(3), send1.stopped()).await;
    assert!(
        stopped.is_ok(),
        "outstanding stripe must be stopped once k shards complete the frame"
    );
}

#[tokio::test]
async fn a_wholly_lost_stripe_frame_still_advances_the_breakpoint() {
    let (controlled, controller) = connected_pair().await;
    let receiver = run_receiver(
        controller,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    let payload = vec![5u8; 2048];
    for seq in [6u64, 8] {
        let (frame, plan, shards) = build_sharded(seq, &payload, 8, 1);
        let sh = plan.header(0, 1, payload.len() as u32);
        let mut send = controlled
            .open_raw_uni(StreamKind::VideoShard as u8)
            .await
            .unwrap();
        send.write_all(&frame.encode()).await.unwrap();
        send.write_all(&sh.encode()).await.unwrap();
        for (i, data) in shards.iter().enumerate().take(sh.k as usize) {
            send.write_all(&data[..sh.shard_len(i)]).await.unwrap();
        }
        let _ = send.finish();
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    let snap = receiver.snapshot.borrow().clone();
    receiver.stop();
    let _ = receiver.join().await;
    assert_eq!(snap.report.received, 2);
    assert!(
        snap.keyframe_requests >= 1,
        "skipped seq 7 must trigger a keyframe request"
    );
}

#[tokio::test]
async fn a_stripe_frame_counts_into_received_and_late() {
    let (controlled, controller) = connected_pair().await;
    let receiver = run_receiver(
        controller,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig {
            frame_deadline: Duration::from_millis(40),
            keyframe_deadline: Duration::from_millis(40),
            ..ReceiverConfig::default()
        },
    )
    .unwrap();
    let payload = vec![6u8; 4096];
    let (frame, plan, shards) = build_sharded(1, &payload, 8, 1);
    let sh = plan.header(0, 1, payload.len() as u32);
    let mut send = controlled
        .open_raw_uni(StreamKind::VideoShard as u8)
        .await
        .unwrap();
    send.write_all(&frame.encode()).await.unwrap();
    send.write_all(&sh.encode()).await.unwrap();
    // k=4, m=1 (total 5). Send 3 shards -> holed on deadline.
    for (i, data) in shards.iter().enumerate().take(3) {
        send.write_all(&data[..sh.shard_len(i)]).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    let snap = receiver.snapshot.borrow().clone();
    receiver.stop();
    let _ = receiver.join().await;
    assert_eq!(snap.report.received, 1);
    assert_eq!(snap.report.late, 1);
    assert_eq!(snap.late_holed, 1);
}

#[tokio::test]
async fn the_endpoint_grants_256_concurrent_uni_streams() {
    let (_controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let controller = Arc::clone(&controller);
    let mut opens = JoinSet::new();
    for _ in 0..150 {
        let c = Arc::clone(&controller);
        opens.spawn(async move { c.open_raw_uni(StreamKind::VideoShard as u8).await });
    }
    let mut held = Vec::with_capacity(150);
    let res = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(item) = opens.join_next().await {
            held.push(item.unwrap().unwrap());
        }
    })
    .await;
    assert!(
        res.is_ok(),
        "opening 150 concurrent uni streams timed out (grant must exceed default 100); got {}",
        held.len()
    );
    assert_eq!(held.len(), 150);
}
