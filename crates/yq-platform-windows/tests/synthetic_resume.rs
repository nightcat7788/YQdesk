//! Windows media regression without desktop capture or input injection.
//! A test client takes and releases the same DXGI surfaces as the runner.
//! Capture-to-publication omits the compositor, physical screen and input path.
//! Run with cargo test --release -p yq-platform-windows --features testutil
//! --test synthetic_resume -- --ignored --nocapture --test-threads=1.

use std::sync::Arc;
use std::time::{Duration, Instant};

use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{ReceiverConfig, run_receiver};
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::Codec;
use yq_core::testutil::connected_pair_on_with;
use yq_core::transport::CongestionControl;
use yq_core::transport::impair::Profile;
use yq_platform_windows::flutter_present::{FlutterDxgiPresenter, FlutterSurfacePool};
use yq_platform_windows::media::{controlled_media_synth, controller_decoder};
use yq_platform_windows::synth_capture::SynthDetail;

#[tokio::test]
#[ignore = "需要 Windows 显卡和硬件编解码"]
async fn desktop_restarts_on_the_same_transport_and_surface_pool() {
    check_resume(
        "clean",
        Profile::CLEAN,
        120,
        CongestionControl::Cubic,
        SynthDetail::Plain,
    )
    .await;
}

#[tokio::test]
#[ignore = "需要 Windows 显卡和硬件编解码"]
async fn desktop_restarts_under_two_percent_loss() {
    check_resume(
        "loss2",
        loss2(),
        120,
        CongestionControl::Cubic,
        SynthDetail::Plain,
    )
    .await;
}

fn loss2() -> Profile {
    Profile {
        loss: 0.02,
        delay: Duration::from_millis(15),
        jitter: Duration::ZERO,
        ..Profile::CLEAN
    }
}

// The simulated network and the controller must keep running during a
// synchronous Media Foundation restart, as they do in the application.
fn desktop_cc() -> CongestionControl {
    match std::env::var("YQ_TEST_CC").as_deref() {
        Ok("bbr3") => CongestionControl::Bbr3,
        Ok("cubic") => CongestionControl::Cubic,
        Ok("delay") => CongestionControl::Delay,
        Err(_) => CongestionControl::DESKTOP,
        _ => panic!("expected YQ_TEST_CC=bbr3, cubic or delay"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "需要 Windows 显卡和硬件编解码"]
async fn hd_desktop_under_loss() {
    check_hd("hd", loss2(), SynthDetail::Plain).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "需要 Windows 显卡和硬件编解码"]
async fn rich_hd_desktop_under_loss() {
    check_hd("hd_rich", loss2(), SynthDetail::Rich).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "需要 Windows 显卡和硬件编解码"]
async fn hd_desktop_clean() {
    check_hd("hd_clean", Profile::CLEAN, SynthDetail::Rich).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "需要 Windows 显卡和硬件编解码"]
async fn hd_desktop_bandwidth_limited() {
    check_hd("hd_cap4", Profile::capped(4, 7), SynthDetail::Plain).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "需要 Windows 显卡和硬件编解码"]
async fn hd_desktop_under_loss_and_jitter() {
    check_hd("hd_jitter", Profile::m4_correlated(7), SynthDetail::Plain).await;
}

async fn check_hd(label: &str, profile: Profile, detail: SynthDetail) {
    check_resume(label, profile, 600, desktop_cc(), detail).await;
}

async fn check_resume(
    label: &str,
    profile: Profile,
    gop: u32,
    cc: CongestionControl,
    detail: SynthDetail,
) {
    let (remote, session, _link) = connected_pair_on_with(profile, cc).await;
    println!("{label} controller {cc:?}");
    // Keep the original Cubic pressure case comparable to +28. HD uses
    // the desktop HD encoder GOP, without an extra periodic IDR request.
    let mut config = SenderConfig::default();
    if gop == 600 {
        config.keyframe_interval = 0;
    }
    let pool = Arc::new(FlutterSurfacePool::new());
    let mut last_receipt = 0;
    let mut held = None;

    for phase in ["initial", "resume"] {
        let start = Instant::now();
        let began_ns = monotonic_ns();
        if phase == "resume" {
            session.discard_queued_video();
        }
        let (gpu, decoder) = controller_decoder(Codec::H264, 1920, 1080).unwrap();
        let presenter = FlutterDxgiPresenter::new(&gpu, Arc::clone(&pool), 1920, 1080).unwrap();
        assert_eq!(
            pool.frame_metrics(),
            (0, 0, 0),
            "allocation is not publication"
        );
        let receiver = run_receiver(
            Arc::clone(&session),
            decoder,
            presenter,
            ReceiverConfig::default(),
        )
        .unwrap();
        let media = controlled_media_synth(Codec::H264, 1920, 1080, 8000, gop, detail, 60).unwrap();
        let sender = run_sender(Arc::clone(&remote), media.capture, media.encoder, config).unwrap();

        let mut first_ms = None;
        let mut reads = 0;
        while start.elapsed() < Duration::from_secs(6) {
            let (receipt, width, height) = pool.frame_metrics();
            if receipt != 0 && receipt != last_receipt {
                assert!(receipt > last_receipt);
                assert_eq!((width, height), (1920, 1080));
                let surface = pool.acquire_surface().expect("published surface");
                assert!(!surface.dxgi_shared_handle.is_null());
                assert!(surface.submitted_ns >= began_ns);
                first_ms.get_or_insert(start.elapsed().as_millis());
                if let Some((id, ns)) = held.take() {
                    // The runner can release the previous texture after resume.
                    assert_ne!(id, surface.slot_id);
                    pool.release_surface(id, ns);
                }
                pool.release_surface(surface.slot_id, surface.submitted_ns);
                last_receipt = receipt;
                reads += 1;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let observed_until = monotonic_ns();
        let traces = receiver.drain_traces();
        {
            let tx = sender.snapshot.borrow();
            let rx = receiver.snapshot.borrow();
            println!(
                "{label} {phase}: merged {} keyframe requests, {} frame holes, {} starved, parity {} bytes",
                rx.coalesced_keyframe_requests, rx.late_holed, rx.late_starved, tx.fec_parity_bytes
            );
            println!(
                "{label} {phase}: latest decoded payload rate {} B/s",
                rx.decoded_bytes_per_sec
            );
            println!(
                "{label} {phase}: wrote {} last {} keyframes {} requests {} stopped {} timed_out {} FEC {} | receiver seq {} waiting {} recovered {} report {:?}",
                tx.written_frames,
                tx.last_seq_sent,
                tx.keyframes,
                tx.keyframe_requests,
                tx.stopped_writes,
                tx.write_bound_drops,
                tx.fec_frames,
                rx.last_seq,
                rx.awaiting_keyframe,
                rx.fec_recovered,
                rx.report
            );
        }
        if phase == "initial" {
            let old = pool.acquire_surface().expect("surface held across pause");
            held = Some((old.slot_id, old.submitted_ns));
        }
        receiver.stop();
        pool.clear_active();
        sender.stop();
        tokio::time::timeout(Duration::from_secs(10), async {
            receiver.join().await.unwrap();
            sender.join().await.unwrap();
        })
        .await
        .expect("stop took too long");
        assert!(pool.acquire_surface().is_none());
        assert_eq!(pool.frame_metrics(), (0, 0, 0));

        // The two ends share the same monotonic clock. Include every traced
        // publication, independent of whether the polling client saw it.
        assert!(
            traces.iter().all(|t| t.capture_ns >= began_ns),
            "stale frame"
        );
        let mut costs: Vec<_> = traces
            .iter()
            .map(|t| t.submitted_ns - t.capture_ns)
            .collect();
        costs.sort_unstable();
        assert!(!costs.is_empty(), "no {label} frames on {phase}");
        let ms = |p: usize| costs[(costs.len() * p).div_ceil(100) - 1] as f64 / 1e6;
        let mut times: Vec<_> = traces.iter().map(|t| t.submitted_ns).collect();
        times.sort_unstable();
        let gap = times
            .windows(2)
            .map(|w| w[1] - w[0])
            .max()
            .unwrap_or_default();
        // Include a stall at the end of the sample. A single early IDR followed
        // by silence must not look like a zero-gap run.
        let tail = observed_until.saturating_sub(*times.last().unwrap());
        let first = first_ms.expect("no readable DXGI surface");
        println!(
            "{label} {phase}: first {first} ms, {reads} reads, {} traces, capture-to-DXGI p50 {:.2} p95 {:.2} p99 {:.2} ms, max gap {:.2} ms, tail {:.2} ms",
            costs.len(),
            ms(50),
            ms(95),
            ms(99),
            gap as f64 / 1e6,
            tail as f64 / 1e6
        );
        assert!(
            first < 3000 && reads >= 30 && gap.max(tail) < 2_000_000_000,
            "desktop did not resume reliably"
        );
        assert!(held.is_none() || phase == "initial");
    }
}
