//! Synthetic 300-frame measurement, adapted from the yq-core FEC integration fixture.
//! In a disposable source checkout copy this to crates/yq-core/examples/fec_pair.rs,
//! then run cargo run --locked --release -p yq-core --features testutil --example fec_pair -- 7.
//! Append "auto" to test the default sender's redundancy policy with the same input.
//! Output columns are seed, submissions, confirmed samples, p95 capture-to-render ns,
//! p95 and max submission gaps (ns), p95 header-to-submit ns, recoveries, parity bytes,
//! gaps >= 1s, initial wait, trailing silence until the end of input, keyframes, late frames.
use std::time::Duration;

use yq_core::media::fec::{FecConfig, FecMode, FecRatio};
use yq_core::media::recv::{ReceiverConfig, run_receiver};
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::FEATURE_FEC;
use yq_core::testutil::{
    FakeCapture, FakeDecoder, FakeEncoder, FakePresenter, connected_pair_on_with_features,
};
use yq_core::transport::CongestionControl;
use yq_core::transport::impair::Profile;

const FRAME_PERIOD: Duration = Duration::from_nanos(16_666_667);

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let seed: u64 = std::env::args().nth(1).expect("seed").parse().unwrap();
    let auto = match std::env::args().nth(2).as_deref() {
        Some("auto") => true,
        Some("fixed") | None => false,
        _ => panic!("choose fixed or auto"),
    };
    let (remote, session, _net) = connected_pair_on_with_features(
        Profile::m4(seed),
        CongestionControl::Cubic,
        FEATURE_FEC,
        0,
    )
    .await;
    let receiver = run_receiver(
        session,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote.clone(),
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 4 * 1024,
        },
        SenderConfig {
            fec: FecConfig {
                mode: if auto {
                    FecMode::Auto
                } else {
                    FecMode::Fixed(FecRatio(8))
                },
                stripes: 8,
            },
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let mut start_ns = 0;
    let mut end_ns = 0;
    let verbose = std::env::var_os("YQ_TRACE_GAPS").is_some();
    tokio::time::timeout(Duration::from_secs(30), async {
        let start = tokio::time::Instant::now();
        start_ns = yq_core::clock::monotonic_ns();
        for i in 0..300 {
            tokio::time::sleep_until(start + FRAME_PERIOD * i).await;
            control.push_frame();
            if i%6==5 && verbose {
                let s=sender.snapshot.borrow().clone();
                let r=receiver.snapshot.borrow().clone();
                eprintln!("{:4} sent {:3} seq {:3} recv {:3} dec {:3} seq {:3} late {} stale {} kf {}/{}/{} hold {} rec {} fec {}/{} rtt {:?}",
                    start.elapsed().as_millis(),s.written_frames,s.last_seq_sent,r.report.received,r.report.decoded,r.report.last_decoded_seq,r.report.late,r.report.dropped_stale,s.keyframes,s.keyframe_requests,r.keyframe_requests,s.held_frames,s.recovery_episodes,s.fec_frames,s.fec_ratio_num,remote.rtt());
            }
        }
        end_ns = yq_core::clock::monotonic_ns();
        tokio::time::sleep(Duration::from_millis(650)).await;
    })
    .await
    .expect("fec loss run timeout");
    let s_snap = sender.snapshot.borrow().clone();
    let r_snap = receiver.snapshot.borrow().clone();
    let mut traces = receiver.drain_traces();
    traces.sort_unstable_by_key(|t| t.submitted_ns);
    let mut lat: Vec<_> = traces.iter().filter_map(|t| t.glass_to_glass_ns).collect();
    let mut gaps: Vec<_> = traces
        .windows(2)
        .map(|p| p[1].submitted_ns - p[0].submitted_ns)
        .collect();
    let mut work: Vec<_> = traces
        .iter()
        .map(|t| t.submitted_ns.saturating_sub(t.header_ns))
        .collect();
    lat.sort_unstable();
    gaps.sort_unstable();
    work.sort_unstable();
    let p95 = |n: usize| (n * 95).div_ceil(100) - 1;
    println!(
        "sample {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
        seed,
        traces.len(),
        lat.len(),
        lat[p95(lat.len())],
        gaps[p95(gaps.len())],
        gaps.last().unwrap(),
        work[p95(work.len())],
        r_snap.fec_recovered,
        s_snap.fec_parity_bytes,
        gaps.iter().filter(|&&n| n >= 1_000_000_000).count(),
        traces
            .first()
            .unwrap()
            .submitted_ns
            .saturating_sub(start_ns),
        end_ns.saturating_sub(traces.last().unwrap().submitted_ns),
        s_snap.keyframes,
        r_snap.report.late
    );
    if verbose {
        for pair in traces.windows(2) {
            let span = pair[1].submitted_ns - pair[0].submitted_ns;
            if span > 150_000_000 {
                eprintln!(
                    "gap {}ms seq {} -> {} capture diff {}ms front {:?} back {:?}",
                    span / 1_000_000,
                    pair[0].seq,
                    pair[1].seq,
                    pair[1].capture_ns.saturating_sub(pair[0].capture_ns) / 1_000_000,
                    pair[0].glass_to_glass_ns,
                    pair[1].glass_to_glass_ns
                );
            }
        }
    }
    sender.stop();
    receiver.stop();
    let _ = sender.join().await;
    let _ = receiver.join().await;
    assert!(r_snap.presented > 0);
    if !auto {
        assert!(s_snap.fec_parity_bytes > 0 && r_snap.fec_frames > 0);
    }
}
