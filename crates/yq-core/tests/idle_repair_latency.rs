//! cargo test --locked --release -p yq-core --test idle_repair_latency -- --ignored --nocapture
//! Isolate sender recovery from receiver loss detection. After reading the last
//! frame of each update, discard it and request a keyframe over real QUIC. Read
//! complete streams directly and acknowledge decoded pages. No presentation
//! or new captures during recovery. The capture and codec are synthetic.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::timeout;
use yq_core::clock::monotonic_ns;
use yq_core::input::run_input;
use yq_core::media::refine::StaticRefineConfig;
use yq_core::media::send::{SenderConfig, run_sender_with_refine};
use yq_core::platform::{CodedFrame, Decoder, InputInjector, PlatformError};
use yq_core::protocol::{ControlMessage, InputEvent, InputKind, ReceiverReport, permission};
use yq_core::stats::Samples;
use yq_core::testutil::{
    FakeCapture, FakeCaptureControl, FakeDecoder, FakeEncoder, FakeFrame,
    connected_pair_on_with_grant,
};
use yq_core::transport::controller::ControllerSession;
use yq_core::transport::impair::Profile;
use yq_core::transport::{CongestionControl, Incoming};

const REPAIRS: usize = 6;
const LIMIT: Duration = Duration::from_secs(3);

struct Scroll {
    source: FakeCaptureControl,
    injected: Arc<Mutex<Vec<u64>>>,
}

impl InputInjector for Scroll {
    fn inject(&mut self, kind: &InputKind) -> Result<(), PlatformError> {
        if let InputKind::Wheel { x, .. } = *kind {
            let mut times = self.injected.lock().unwrap();
            assert_eq!(usize::from(x), times.len());
            times.push(self.source.push_frame().capture_ns);
        }
        Ok(())
    }
    fn release_all(&mut self) -> Result<(), PlatformError> {
        Ok(())
    }
}

// Ignore residual passes from the previous page. Once the reference chain
// breaks, even a complete delta with the correct marker cannot repair it.
async fn read_page(
    client: &ControllerSession,
    marker: u64,
    anchor: Option<u64>,
) -> Result<(CodedFrame, u64, u64), &'static str> {
    let mut request_ns = 0;
    let mut discarded = 0;
    loop {
        let stream = client
            .next_frame_stream()
            .await
            .map_err(|_| "stream")?
            .ok_or("closed")?;
        let header = stream.header.clone();
        let data = stream
            .read_payload(Instant::now() + LIMIT)
            .await
            .map_err(|_| "payload")?;
        let read_ns = monotonic_ns();
        let page = u64::from_le_bytes(data[..8].try_into().unwrap());
        if page < marker {
            continue;
        }
        assert_eq!(page, marker);
        if let Some(after_seq) = anchor {
            if request_ns == 0 {
                if header.seq <= after_seq {
                    return Err("expected_new_frame");
                }
                // A burst of requests can trigger an encoder rebuild. Losing
                // that IDR also requires a *later* IDR of the same page.
                if header.is_keyframe() {
                    println!("discarded_idr marker={marker} seq={}", header.seq);
                }
                discarded = header.seq;
                request_ns = monotonic_ns();
                client
                    .send_control(ControlMessage::KeyframeRequest { after_seq })
                    .await
                    .map_err(|_| "request")?;
                continue;
            }
            if !header.is_keyframe() || header.seq <= discarded || header.capture_ns < request_ns {
                continue;
            }
        }
        assert!(header.is_keyframe());
        return Ok((CodedFrame { header, data }, request_ns, read_ns));
    }
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

async fn measure(seed: u64, candidate: bool) -> bool {
    let profile = Profile {
        delay: Duration::from_millis(15),
        jitter: Duration::from_millis(30),
        correlated_jitter: true,
        loss: 0.02,
        ..Profile::capped(4, seed)
    };
    let (host, client, _network) =
        connected_pair_on_with_grant(profile, CongestionControl::default(), permission::CONTROL)
            .await;
    let (capture, source) = FakeCapture::new(1920, 1080);
    let injected = Arc::new(Mutex::new(Vec::new()));
    let scroll = Scroll {
        source,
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
    let sender = run_sender_with_refine(
        host,
        capture,
        FakeEncoder {
            delay: Duration::from_millis(2),
            frame_bytes: 2048,
        },
        SenderConfig {
            max_fps: 60,
            keyframe_interval: 0,
            ..Default::default()
        },
        StaticRefineConfig {
            prioritize_motion: true,
            repair_on_request: candidate,
            ..StaticRefineConfig::desktop_default()
        },
    )
    .unwrap();
    let mut decoder = FakeDecoder {
        delay: Duration::from_millis(1),
    };
    let mut anchor = None;
    let mut previous = 0;
    let mut inject = Samples::new();
    let mut repairs = Samples::new();
    let mut gaps = Samples::new();
    let mut echoes = Samples::new();
    // First input establishes the reference; omit it from all percentiles.
    for step in 0..=REPAIRS {
        let sent = monotonic_ns();
        let marker = step as u64 + 1;
        input
            .send(InputEvent {
                seq: marker as u32,
                t_ns: sent,
                kind: InputKind::Wheel {
                    x: step as u16,
                    y: 0,
                    dx: 0,
                    dy: 120,
                },
            })
            .unwrap();
        let page = timeout(LIMIT, read_page(&client, marker, anchor))
            .await
            .unwrap_or(Err("timeout"));
        let (frame, requested, read) = match page {
            Ok(page) => page,
            Err(reason) => {
                println!("failure seed={seed} priority={candidate} step={step} reason={reason}");
                break;
            }
        };
        let texture = decoder.decode(&frame).unwrap().unwrap();
        let now = monotonic_ns();
        assert_eq!(texture.downcast_ref::<FakeFrame>().unwrap().marker, marker);
        if step > 0 {
            let inject_ms = ms(injected.lock().unwrap()[step] - sent);
            let repair_ms = ms(read - requested);
            let gap_ms = ms(now - previous);
            let echo_ms = ms(now - sent);
            inject.push(inject_ms);
            repairs.push(repair_ms);
            gaps.push(gap_ms);
            echoes.push(echo_ms);
            println!(
                "sample seed={seed} priority={candidate} step={step} inject_ms={inject_ms:.3} repair_ms={repair_ms:.3} gap_ms={gap_ms:.3} echo_ms={echo_ms:.3}"
            );
        }
        previous = now;
        anchor = Some(frame.header.seq);
        // A missing ACK would make the recovery hold expire and force an
        // unrelated IDR on the next page. Report only successful decodes.
        client
            .send_control(ControlMessage::ReceiverReport(ReceiverReport {
                received: frame.header.seq + 1,
                decoded: marker,
                dropped_stale: 0,
                late: step as u64,
                last_decoded_seq: frame.header.seq,
            }))
            .await
            .unwrap();
    }
    drop(input);
    sender.stop();
    sender.join().await.unwrap();
    input_task.abort();
    let count = injected.lock().unwrap().len();
    println!(
        "trial seed={seed} priority={candidate} inputs={count} unique={} inject_p95_ms={:.3} repair_p95_ms={:.3} echo_p95_ms={:.3} gap_p99_ms={:.3} max_gap_ms={:.3}",
        repairs.len(),
        inject.percentile(95.0).unwrap_or(f64::NAN),
        repairs.percentile(95.0).unwrap_or(f64::NAN),
        echoes.percentile(95.0).unwrap_or(f64::NAN),
        gaps.percentile(99.0).unwrap_or(f64::NAN),
        gaps.max().unwrap_or(f64::NAN)
    );
    count == REPAIRS + 1 && repairs.len() == REPAIRS
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "paired recovery after the final frame is discarded, run in release"]
async fn idle_repair_latency() {
    let mut failures = 0;
    for pair in 0..8 {
        let candidate_first = pair % 2 == 1;
        for on in [candidate_first, !candidate_first] {
            if !measure(37_100 + pair, on).await {
                failures += 1;
            }
        }
    }
    assert_eq!(failures, 0, "incomplete trials; see failure records");
}
