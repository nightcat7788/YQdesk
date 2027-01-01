//! Same build, alternating order, paired packet simulator seeds.
//! cargo test --locked --release -p yq-core --test refine_latency -- --ignored --nocapture --test-threads=1
//! Uses the real input and feedback channels but synthetic capture, codec and
//! presentation. No OS input, desktop capture, or GPU is used.

use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::{Instant, sleep, sleep_until};
use yq_core::clock::monotonic_ns;
use yq_core::input::run_input;
use yq_core::media::recv::{ReceiverConfig, run_receiver};
use yq_core::media::refine::StaticRefineConfig;
use yq_core::media::send::{SenderConfig, run_sender_with_refine};
use yq_core::platform::{InputInjector, PlatformError, Presenter, VideoTexture};
use yq_core::protocol::{
    ControlMessage, FEATURE_INPUT_ECHO, InputEvent, InputKind, our_features, permission,
};
use yq_core::stats::Samples;
use yq_core::testutil::{
    FakeCapture, FakeDecoder, FakeEncoder, FakeFrame, FakePresenter, connected_pair_on_with_grant,
};
use yq_core::transport::impair::Profile;
use yq_core::transport::{CongestionControl, Incoming};

const BURSTS: usize = 6;
const MOVES: usize = 26;
const COUNT: usize = BURSTS * MOVES;

struct Scroll {
    capture: Box<dyn FnMut() -> u64 + Send>,
    injected: Arc<Mutex<Vec<u64>>>,
}

impl InputInjector for Scroll {
    fn inject(&mut self, kind: &InputKind) -> Result<(), PlatformError> {
        if let InputKind::Wheel { x, .. } = *kind {
            let mut times = self.injected.lock().unwrap();
            // Reliable wheel events are ordered. One new page per event.
            assert_eq!(usize::from(x), times.len());
            times.push((self.capture)());
        }
        Ok(())
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        Ok(())
    }
}

struct Display {
    presenter: FakePresenter,
    submissions: Arc<Mutex<Vec<(usize, u64)>>>,
}

impl Presenter for Display {
    fn present(&mut self, texture: &VideoTexture) -> Result<u64, PlatformError> {
        let time = self.presenter.present(texture)?;
        let index = texture.downcast_ref::<FakeFrame>().unwrap().marker as usize - 1;
        self.submissions.lock().unwrap().push((index, time));
        Ok(time)
    }

    fn take_rendered(&mut self) -> Option<(u64, u64)> {
        self.presenter.take_rendered()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Comparison {
    Toggle,
    Repair,
    Pacing,
    InputEcho,
}

async fn measure(seed: u64, candidate: bool, comparison: Comparison) {
    let prioritize_motion =
        comparison != Comparison::InputEcho && (comparison != Comparison::Toggle || candidate);
    let profile = Profile {
        delay: Duration::from_millis(15),
        jitter: Duration::from_millis(30),
        correlated_jitter: true,
        loss: 0.02,
        ..Profile::capped(4, seed)
    };
    let (host, client, network) =
        connected_pair_on_with_grant(profile, CongestionControl::default(), permission::CONTROL)
            .await;
    let (capture, source) = FakeCapture::new(1920, 1080);
    if comparison == Comparison::InputEcho {
        let flags = our_features() | if candidate { FEATURE_INPUT_ECHO } else { 0 };
        let mut features = host.subscribe_peer_features();
        client
            .send_control(ControlMessage::Features { flags })
            .await
            .unwrap();
        tokio::time::timeout(
            Duration::from_secs(3),
            features.wait_for(|f| f.bits() == flags),
        )
        .await
        .unwrap()
        .unwrap();
    }
    let injected = Arc::new(Mutex::new(Vec::new()));
    let capture_page: Box<dyn FnMut() -> u64 + Send> = if comparison == Comparison::InputEcho {
        // Let the app draw after injection returns. Keep marker order on bursts
        // and keep the simulated paint delay out of the input measurement.
        let (tx, mut pages) = tokio::sync::mpsc::unbounded_channel::<Instant>();
        tokio::spawn(async move {
            while let Some(due) = pages.recv().await {
                sleep_until(due).await;
                source.push_frame();
            }
        });
        Box::new(move || {
            let time = monotonic_ns();
            tx.send(Instant::now() + Duration::from_millis(8)).unwrap();
            time
        })
    } else {
        Box::new(move || source.push_frame().capture_ns)
    };
    let scroll = Scroll {
        capture: capture_page,
        injected: injected.clone(),
    };
    let remote = host.clone();
    let input_task = tokio::spawn(async move {
        let Some(Incoming::Input(recv)) = remote.next_incoming().await.unwrap() else {
            panic!("expected input stream");
        };
        run_input(remote, recv, Box::new(scroll)).await.unwrap()
    });
    let input = client.open_input().await.unwrap();
    let submissions = Arc::new(Mutex::new(Vec::new()));
    let receiver = run_receiver(
        client,
        FakeDecoder {
            delay: Duration::from_millis(1),
        },
        Display {
            presenter: FakePresenter::default(),
            submissions: submissions.clone(),
        },
        ReceiverConfig::default(),
    )
    .unwrap();
    let sender = run_sender_with_refine(
        host,
        capture,
        FakeEncoder {
            delay: Duration::from_millis(2),
            frame_bytes: 8 * 1024,
        },
        SenderConfig {
            max_fps: 60,
            keyframe_interval: 600,
            ..SenderConfig::default()
        },
        StaticRefineConfig {
            prioritize_motion,
            repair_on_request: prioritize_motion && (comparison == Comparison::Pacing || candidate),
            pace_video: prioritize_motion && comparison != Comparison::Repair && candidate,
            ..StaticRefineConfig::desktop_default()
        },
    )
    .unwrap();

    // 26 input events at 60 Hz per burst, 263 ms until the next one.
    let start = Instant::now();
    let mut sent = [0; COUNT];
    for (i, timestamp) in sent.iter_mut().enumerate() {
        let us = 680_000 * (i / MOVES) + 1_000_000 * (i % MOVES) / 60;
        sleep_until(start + Duration::from_micros(us as u64)).await;
        *timestamp = monotonic_ns();
        input
            .send(InputEvent {
                seq: (i + 1) as u32,
                t_ns: *timestamp,
                kind: InputKind::Wheel {
                    x: i as u16,
                    y: 0,
                    dx: 0,
                    dy: 120,
                },
            })
            .unwrap();
    }
    sleep(Duration::from_millis(450)).await;
    drop(input);
    let rx = receiver.snapshot.borrow().clone();
    let link = network.stats();
    sender.stop();
    receiver.stop();
    sender.join().await.unwrap();
    receiver.join().await.unwrap();
    input_task.abort();
    if let Ok(stats) = input_task.await {
        assert_eq!(stats.injected, COUNT as u64);
    }
    let times = injected.lock().unwrap();
    let displayed = submissions.lock().unwrap();
    let mut delivery = Samples::new();
    for (i, &time) in times.iter().enumerate() {
        delivery.push((time - sent[i]) as f64 / 1e6);
    }
    let mut echo = Samples::new();
    let mut gaps = Samples::new();
    let mut first = [None; BURSTS];
    let mut previous = None;
    let mut unique = 0;
    for &(index, time) in displayed.iter() {
        let burst = index / MOVES;
        if let Some((last, t)) = previous {
            if index <= last {
                continue;
            }
            if burst == last / MOVES {
                gaps.push((time - t) as f64 / 1e6);
            }
        }
        previous = Some((index, time));
        first[burst].get_or_insert((time - sent[burst * MOVES]) as f64 / 1e6);
        echo.push((time - sent[index]) as f64 / 1e6);
        unique += 1;
    }
    // The initial burst is cold start, the other five are post-idle resumes.
    let mut resume = Samples::new();
    for &latency in first[1..].iter().flatten() {
        resume.push(latency);
    }
    let tails = (1..=BURSTS)
        .filter(|i| displayed.iter().any(|(index, _)| index + 1 == i * MOVES))
        .count();
    println!(
        "trial seed={seed} priority={candidate} tails={tails} late={} idr={} fec={} recovered={} inputs={} unique={unique} duplicates={} resumed={} inject_p95_ms={:.3} echo_p95_ms={:.3} resume_p95_ms={:.3} gap_p99_ms={:.3} max_gap_ms={:.3} queue_max_ms={:.3} peak_bytes={} lost={} sent_bytes={} first_ms={first:.1?}",
        rx.report.late,
        rx.keyframe_requests,
        rx.fec_frames,
        rx.fec_recovered,
        times.len(),
        displayed.len() - unique,
        first[1..].iter().flatten().count(),
        delivery.percentile(95.0).unwrap_or(f64::NAN),
        echo.percentile(95.0).unwrap_or(f64::NAN),
        resume.percentile(95.0).unwrap_or(f64::NAN),
        gaps.percentile(99.0).unwrap_or(f64::NAN),
        gaps.max().unwrap_or(f64::NAN),
        link.longest_wait.as_secs_f64() * 1000.0,
        link.peak_buffer_bytes,
        link.dropped_loss,
        link.sent_bytes
    );
    assert_eq!(times.len(), COUNT);
    assert!(unique > 0);
    if comparison == Comparison::InputEcho {
        assert_eq!(rx.input_echo_ns.is_some(), candidate);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "paired input feedback in the default desktop configuration, run in release"]
async fn scroll_input_echo() {
    paired_scroll(42_000, 8, Comparison::InputEcho).await;
    paired_scroll(43_000, 8, Comparison::InputEcho).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "paired 2% loss + jitter + bandwidth test, run in release"]
async fn scroll_pause_resume() {
    paired_scroll(35_000, 8, Comparison::Toggle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "independent seeds for the complete motion priority toggle, run in release"]
async fn scroll_validation() {
    paired_scroll(39_000, 16, Comparison::Toggle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "same motion priority on both sides, compare idle repair in release"]
async fn scroll_with_idle_repair() {
    paired_scroll(37_000, 8, Comparison::Repair).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "same motion priority and repair on both sides, compare burst pacing in release"]
async fn scroll_with_input_pacing() {
    paired_scroll(38_000, 16, Comparison::Pacing).await;
}

async fn paired_scroll(seed_base: u64, count: u64, comparison: Comparison) {
    for pair in 0..count {
        let candidate_first = pair % 2 == 1;
        for on in [candidate_first, !candidate_first] {
            measure(seed_base + pair, on, comparison).await;
        }
    }
}
