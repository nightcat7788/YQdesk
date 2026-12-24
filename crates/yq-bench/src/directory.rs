//! The directory scenario (plan 2A Task 14): the M1 keep-rate and M5
//! first-frame commands over the product's real path — a fresh in-process
//! `yq-server` per round (real HTTP and SQLite on loopback, relay off), the
//! product's [`HttpDirectory`] client for register / publish / lookup, and
//! the media over `testutil`'s in-process impaired link into the fake
//! presenter. No window, no desktop, no adapter: the only real network is
//! loopback. Every number this scenario produces is labelled
//! `in-process-loopback`; the real cross-network M5 median and the real
//! network-switch M1 keep rate stay on the plan's formal-measurement list
//! (the `#[ignore]`d tests in `yq-core`'s `network_switch.rs` and the
//! brief's `a_first_frame_over_the_internet` — written there, never run
//! here).
//!
//! Round shapes:
//! - `--runs N` (M5): register both sides, publish the controlled side,
//!   look up by short ID, connect through Task 5's
//!   `connect_controller_addr`, start both pipelines (fake capture, fake
//!   encoder, fake decoder, fake presenter), first frame. Reports
//!   `first_frame_ms` p50/p95 with the lookup and connect stages beside it.
//! - `--keep-runs N` (M1): session up, one frame proven, `blackout`
//!   `--cut-secs` (default 8, under the design's 10 s), restore, frames
//!   resume on the SAME session within 5 s (Task 13's criterion),
//!   `wait_closed` does not complete, and the prompt never ran.
//!   `keep_rate` = passed rounds / N; `--keep-runs 0` skips this part.
//!
//! Every await is bounded: a round that cannot finish is an error, never a
//! hang. The registration code is a throwaway fixture for a loopback server
//! whose database dies with the round (the same pattern as yq-server's
//! api.rs tests).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use iroh::{EndpointAddr, EndpointId, PublicKey, SecretKey};
use serde::Serialize;
use yq_core::clock::monotonic_ns;
use yq_core::directory::{Directory, HttpDirectory};
use yq_core::media::recv::{ReceiverConfig, ReceiverHandle, run_receiver};
use yq_core::media::send::{SenderConfig, SenderHandle, run_sender};
use yq_core::protocol::{Capabilities, Codec, DisplayInfo, our_features, permission};
use yq_core::stats::{Samples, StageStat};
use yq_core::testutil::{
    FakeCapture, FakeCaptureControl, FakeDecoder, FakeEncoder, FakePresenter, endpoint_on,
};
use yq_core::transport::NodeEndpoint;
use yq_core::transport::controlled::{
    AcceptError, AcceptOutcome, AuthHooks, AuthorizerBoxed, ConnectRequest, ControlledSession,
    Decision, TicketTokens, VideoOffer, accept_controller_auth,
};
use yq_core::transport::controller::{ControllerSession, connect_controller_addr};
use yq_core::transport::impair::{ImpairNetwork, Profile};
use yq_server::{RunningServer, ServerOpts, run_api};

use crate::report::{Report, write_json};
use crate::stream::create_parent_dirs;

/// The scenario's report label: these are in-process loopback numbers — a
/// regression floor for M1/M5, never the real cross-network judgment.
pub(crate) const NETWORK_LABEL: &str = "in-process-loopback";

/// M5's in-process floor for `--check`: the first-frame median must not
/// exceed it. Tightened from the design's 500 ms absolute (the
/// cross-network judgment, which stays on the formal-measurement list) to
/// the first formal run's measurement: 0.34 ms p50 (release,
/// `cargo run -p yq-bench --release -- directory --runs 20 --keep-runs 20
/// --cut-secs 8 --report docs/bench/reports/phase2a-directory.json`,
/// `docs/bench/reports/phase2a-directory.json`). 10 ms is ~30x that median
/// — headroom for a loaded machine, an order of magnitude below the old
/// value, and far under the real M5's 500 ms.
pub(crate) const FIRST_FRAME_P50_MAX_MS: f64 = 10.0;

/// M1's keep-rate floor for `--check`: at least this fraction of the keep
/// rounds must hold the same session across the blackout with no reconnect
/// and no prompt. The design's M1 is 99 % across real network switches; the
/// in-process run should sit at 1.0 (each round's blackout is under the 30 s
/// QUIC idle timeout), so this floor only catches a real regression.
pub(crate) const KEEP_RATE_MIN: f64 = 0.99;

/// Frames must resume within this bound after the restore — Task 13's
/// criterion (`an_eight_second_blackout_keeps_the_session...`: frames flow
/// again on the same session; the brief's M1 reuse of it).
const RESUME_BOUND: Duration = Duration::from_secs(5);

/// One round's outer bound, on top of whatever the round's blackout needs:
/// server up, three signed HTTP calls, connect, pipelines, bounded stops.
const ROUND_BOUND: Duration = Duration::from_secs(60);

/// The bound on the first frame's arrival and on each pipeline stop.
const PIPELINE_BOUND: Duration = Duration::from_secs(10);

/// The throwaway registration code of the round's server (a fixture, like
/// yq-server's api.rs tests: a loopback server whose database dies with the
/// round — not a secret, and it never reaches a tracked file).
const CODE: &str = "bench-directory-code";

/// The keep rounds' restore wait adds this margin over the cut before the
/// resume is judged (the blackout must actually elapse; Task 13's test
/// sleeps the cut plus half a second).
const RESTORE_MARGIN: Duration = Duration::from_millis(500);

/// The fake stream's frame size: the 8 KiB fake frames the lane's impaired
/// measurements used (these numbers are a protocol-path floor, not a codec
/// measurement).
const FRAME_BYTES: usize = 8 * 1024;

/// The fake capture's resolution (arbitrary: the fake pipeline never scales
/// anything, the handshake only negotiates the codec).
const CAPTURE_WIDTH: u16 = 1920;
const CAPTURE_HEIGHT: u16 = 1080;

/// The `directory` scenario's options (the brief's CLI).
#[derive(Debug, Clone)]
pub struct DirectoryOpts {
    /// Register both sides, look up by short ID, connect, first frame —
    /// this many times, each round with a fresh in-process server and a
    /// fresh impaired link.
    pub runs: u32,
    /// Session up, blackout `cut_secs`, recover, same session keeps
    /// producing frames — this many times; 0 skips the M1 part.
    pub keep_runs: u32,
    /// The blackout's length in seconds (default 8, under the design's
    /// 10 s requirement).
    pub cut_secs: u64,
    /// The report file.
    pub report: PathBuf,
    /// Check the report against the M1/M5 floors; the caller exits 1 on a
    /// miss.
    pub check: bool,
}

/// What one first-frame round measured.
struct FirstFrameRound {
    lookup_ms: f64,
    connect_ms: f64,
    first_frame_ms: Option<f64>,
}

/// What one keep round measured.
struct KeepRound {
    passed: bool,
    /// Time from the restore to the first presentation past the cut.
    resumed_ms: Option<u64>,
    /// How often the ladder reached the prompt (must stay 0: the trusted
    /// rung admits the controller's registered key).
    prompts: u64,
    frames_before: u64,
    frames_after: u64,
    /// `wait_closed` did not complete within 1 s after the resume: the
    /// session held, no reconnect replaced it.
    session_held: bool,
}

/// The scenario section of the report (`Report::extra`): the M1/M5 numbers
/// the gate reads, labelled `in-process-loopback` like the report itself.
#[derive(Serialize)]
pub struct DirectoryFacts {
    /// `"directory"` — a run of this scenario.
    kind: &'static str,
    /// `"fake-presenter"` — the run presented into the test presenter.
    presented_by: &'static str,
    runs: u32,
    keep_runs: u32,
    cut_secs: u64,
    first_frame_p50_ms: Option<f64>,
    first_frame_p95_ms: Option<f64>,
    lookup_p50_ms: Option<f64>,
    lookup_p95_ms: Option<f64>,
    connect_p50_ms: Option<f64>,
    connect_p95_ms: Option<f64>,
    /// Passed keep rounds / keep rounds; `None` (`--keep-runs 0`) skips the
    /// M1 gate.
    keep_rate: Option<f64>,
    /// Every round's first-frame time, in run order.
    first_frames_ms: Vec<f64>,
    /// Every keep round's record, in run order.
    keep_rounds: Vec<KeepRoundFacts>,
}

/// One keep round's record in the report.
#[derive(Serialize)]
struct KeepRoundFacts {
    passed: bool,
    resumed_ms: Option<u64>,
    prompts: u64,
    frames_before: u64,
    frames_after: u64,
    session_held: bool,
}

/// Runs the scenario and writes the report to `opts.report`. No printing
/// (the caller owns the table).
pub fn run_directory(opts: &DirectoryOpts) -> Result<Report, String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    let (facts, stages, notes) = rt.block_on(run_all(opts))?;
    create_parent_dirs(&opts.report)?;

    let report = Report {
        title: format!(
            "directory {runs} runs {keep} keep runs {cut} s cut ({NETWORK_LABEL})",
            runs = opts.runs,
            keep = opts.keep_runs,
            cut = opts.cut_secs
        ),
        env: crate::report::collect_env(),
        network_label: NETWORK_LABEL.to_string(),
        stages,
        notes,
        extra: Some(
            serde_json::to_value(&facts).map_err(|e| format!("serializing the facts: {e}"))?,
        ),
    };
    write_json(&opts.report, &report)
        .map_err(|e| format!("writing {}: {e}", opts.report.display()))?;
    Ok(report)
}

/// The rounds: `runs` first-frame rounds, then `keep_runs` keep rounds. A
/// failed round is a failed scenario (the error carries the reason); the
/// numbers never silently shrink.
async fn run_all(
    opts: &DirectoryOpts,
) -> Result<(DirectoryFacts, Vec<StageStat>, Vec<String>), String> {
    let cut = Duration::from_secs(opts.cut_secs);

    let mut lookups_ms: Vec<f64> = Vec::new();
    let mut connects_ms: Vec<f64> = Vec::new();
    let mut first_frames_ms: Vec<f64> = Vec::new();
    for run in 0..opts.runs {
        let round = tokio::time::timeout(ROUND_BOUND, first_frame_round())
            .await
            .map_err(|_| format!("first-frame round {run} did not finish within its bound"))?
            .map_err(|e| format!("first-frame round {run}: {e}"))?;
        lookups_ms.push(round.lookup_ms);
        connects_ms.push(round.connect_ms);
        if let Some(ms) = round.first_frame_ms {
            first_frames_ms.push(ms);
        }
    }

    let mut keep_rounds: Vec<KeepRound> = Vec::new();
    for round in 0..opts.keep_runs {
        let bound = ROUND_BOUND + cut;
        let round = tokio::time::timeout(bound, keep_round(cut))
            .await
            .map_err(|_| format!("keep round {round} did not finish within its bound"))?
            .map_err(|e| format!("keep round {round}: {e}"))?;
        keep_rounds.push(round);
    }

    let mut stages = Vec::new();
    push_stage(&mut stages, "lookup_ms", &lookups_ms);
    push_stage(&mut stages, "connect_ms", &connects_ms);
    push_stage(&mut stages, "first_frame_ms", &first_frames_ms);

    let facts = DirectoryFacts {
        kind: "directory",
        presented_by: "fake-presenter",
        runs: opts.runs,
        keep_runs: opts.keep_runs,
        cut_secs: opts.cut_secs,
        first_frame_p50_ms: percentile(&first_frames_ms, 50.0),
        first_frame_p95_ms: percentile(&first_frames_ms, 95.0),
        lookup_p50_ms: percentile(&lookups_ms, 50.0),
        lookup_p95_ms: percentile(&lookups_ms, 95.0),
        connect_p50_ms: percentile(&connects_ms, 50.0),
        connect_p95_ms: percentile(&connects_ms, 95.0),
        keep_rate: keep_rate(&keep_rounds),
        first_frames_ms,
        keep_rounds: keep_rounds
            .iter()
            .map(|round| KeepRoundFacts {
                passed: round.passed,
                resumed_ms: round.resumed_ms,
                prompts: round.prompts,
                frames_before: round.frames_before,
                frames_after: round.frames_after,
                session_held: round.session_held,
            })
            .collect(),
    };

    let notes = vec![
        format!(
            "{NETWORK_LABEL}: every number here is an in-process regression \
             floor; the real cross-network M5 median and the real \
             network-switch M1 keep rate stay on the plan's \
             formal-measurement list"
        ),
        "presented_by: fake-presenter — in-process run: the first frame ends \
         at decode → presenter, no window, no vsync"
            .to_string(),
        "connect_ms is dial + handshake + auth as one stage: \
         connect_controller_addr does not expose the dial/handshake split"
            .to_string(),
        "each round: a fresh in-process yq-server (real HTTP + SQLite on \
         loopback, relay off), a fresh impaired link, the product's \
         HttpDirectory client for register/publish/lookup"
            .to_string(),
    ];
    Ok((facts, stages, notes))
}

/// One full path the product takes on a directory connect, fresh end to
/// end: server, impaired link, both endpoints, register / publish / lookup,
/// accept (the trusted rung), connect, pipelines, first frame.
async fn first_frame_round() -> Result<FirstFrameRound, String> {
    let bench = RoundBench::start().await?;
    let outcome = first_frame_body(&bench).await;
    bench.teardown().await;
    outcome
}

async fn first_frame_body(bench: &RoundBench) -> Result<FirstFrameRound, String> {
    let (lookup_ms, prompts, accept, addr) = lookup_and_accept(bench).await?;

    let started = Instant::now();
    let session = connect_controller_addr(
        &bench.controller,
        &addr,
        caps(),
        permission::CONTROL,
        None,
        None,
        || {},
        our_features(),
    )
    .await
    .map_err(|e| format!("connect: {e}"))?;
    let connect_ms = started.elapsed().as_secs_f64() * 1000.0;
    let remote = collect_session(accept, &prompts).await?;

    let (first_frame_ms, receiver, _control, sender) =
        first_frame_of(&remote, Arc::new(session)).await?;
    stop_pipelines(receiver, sender).await;
    Ok(FirstFrameRound {
        lookup_ms,
        connect_ms,
        first_frame_ms: Some(first_frame_ms),
    })
}

/// One keep round: the same path, then one frame proven, the blackout, the
/// restore, and Task 13's criteria on the SAME session.
async fn keep_round(cut: Duration) -> Result<KeepRound, String> {
    let bench = RoundBench::start().await?;
    let outcome = keep_body(&bench, cut).await;
    bench.teardown().await;
    outcome
}

async fn keep_body(bench: &RoundBench, cut: Duration) -> Result<KeepRound, String> {
    let (_lookup_ms, prompts, accept, addr) = lookup_and_accept(bench).await?;
    let session = connect_controller_addr(
        &bench.controller,
        &addr,
        caps(),
        permission::CONTROL,
        None,
        None,
        || {},
        our_features(),
    )
    .await
    .map_err(|e| format!("connect: {e}"))?;
    let remote = collect_session(accept, &prompts).await?;
    let session = Arc::new(session);

    let (_first_frame_ms, receiver, control, sender) =
        first_frame_of(&remote, Arc::clone(&session)).await?;
    // The presentations before the cut, counted from the receiver's own
    // trace ring — the snapshot's `presented` counter only refreshes every
    // report interval (100 ms), and the resume judgment must not race that
    // lag (the first formal run's round records showed exactly that race:
    // half the rounds read frames_before 0 off the stale snapshot).
    let frames_before = drain_presentations(&receiver);

    // The switch: `cut` of blackout, restored with blackout(ZERO). The
    // session object is never replaced — that IS "no reconnect"; a
    // reconnect would tear this session down and the pushes after the
    // restore would find no pipeline.
    bench.network.blackout(cut);
    tokio::time::sleep(cut + RESTORE_MARGIN).await;
    bench.network.blackout(Duration::ZERO);
    let restore_at = Instant::now();

    // Frames resume on the same session within the resume bound: push
    // frames and wait for a NEW presentation to land in the trace ring.
    let mut resumed_ms = None;
    let mut frames_new = 0;
    while restore_at.elapsed() < RESUME_BOUND {
        control.push_frame();
        frames_new = drain_presentations(&receiver);
        if frames_new > 0 {
            resumed_ms = Some(restore_at.elapsed().as_millis() as u64);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let frames_after = frames_before + frames_new;

    // The session held: wait_closed does not complete.
    let held = tokio::time::timeout(Duration::from_secs(1), session.wait_closed()).await;
    let session_held = held.is_err();
    let prompts = prompts.load(Ordering::SeqCst);

    stop_pipelines(receiver, sender).await;
    let passed = resumed_ms.is_some() && session_held && prompts == 0;
    Ok(KeepRound {
        passed,
        resumed_ms,
        prompts,
        frames_before,
        frames_after,
        session_held,
    })
}

/// The shared front of every round: lookup by short ID (timed here), the
/// sanity check that the directory points at the registered machine, and
/// the controlled side's accept with the trusted rung. Returns the lookup
/// time, the prompt counter (the assertion surface for "no prompt"), the
/// accept task's handle and the looked-up address.
#[allow(clippy::type_complexity)]
async fn lookup_and_accept(
    bench: &RoundBench,
) -> Result<
    (
        f64,
        Arc<AtomicU64>,
        tokio::task::JoinHandle<Result<AcceptOutcome, AcceptError>>,
        EndpointAddr,
    ),
    String,
> {
    let started = Instant::now();
    let reply = bench
        .controller_dir
        .lookup(&bench.controller_secret, &bench.controlled_short_id)
        .await
        .map_err(|e| format!("lookup: {e}"))?;
    let lookup_ms = started.elapsed().as_secs_f64() * 1000.0;

    // The directory must point at the registered machine (Review Focus 3's
    // before-anything identity check — the bench asserts the happy path's).
    if reply.public_key != bench.controlled_public.to_string() {
        return Err(format!(
            "the directory points at {} but the registered machine is {}",
            reply.public_key, bench.controlled_public
        ));
    }
    let addr = reply.endpoint_addr.ok_or_else(|| {
        "the lookup returned no address: the controlled side is offline".to_string()
    })?;

    let (hooks, prompts) = hooks_for(bench.controller.addr.id);
    let controlled = bench.controlled.clone();
    let accept = tokio::spawn(async move {
        accept_controller_auth(
            &controlled,
            offer(),
            false,
            TicketTokens::default(),
            hooks,
            our_features(),
        )
        .await
    });
    Ok((lookup_ms, prompts, accept, addr))
}

/// The pipelines' first frame: sender and receiver started on the two
/// sessions, one frame pushed, the first presentation awaited. Returns the
/// ms from the pipelines' start (both handles in hand — weaknet's anchor)
/// and the live handles, so a keep round can go on streaming through the
/// same pipeline. Stops nothing: the caller stops.
///
/// The first pushed frame is seq 0, and seq 0 is always a keyframe
/// (send.rs's keyframe rule), so the receiver's start-up NO_BREAK state
/// clears on it and the frame presents.
async fn first_frame_of(
    remote: &Arc<ControlledSession>,
    session: Arc<ControllerSession>,
) -> Result<(f64, ReceiverHandle, Arc<FakeCaptureControl>, SenderHandle), String> {
    let (capture, control) = FakeCapture::new(CAPTURE_WIDTH, CAPTURE_HEIGHT);
    let control = Arc::new(control);
    let sender = run_sender(
        Arc::clone(remote),
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: FRAME_BYTES,
        },
        SenderConfig::default(),
    )
    .map_err(|_| "run_sender must be called inside a runtime".to_string())?;
    let receiver = run_receiver(
        session,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .map_err(|_| "run_receiver must be called inside a runtime".to_string())?;

    // Anchor: both handles in hand (weaknet's first-present anchor).
    let started_ns = monotonic_ns();
    control.push_frame();
    let first_ns = wait_first_frame(&receiver, PIPELINE_BOUND).await?;
    let first_frame_ms = first_ns.saturating_sub(started_ns) as f64 / 1e6;
    Ok((first_frame_ms, receiver, control, sender))
}

/// Waits for the receiver's first presentation, bounded.
async fn wait_first_frame(receiver: &ReceiverHandle, bound: Duration) -> Result<u64, String> {
    let deadline = tokio::time::Instant::now() + bound;
    loop {
        if let Some(ns) = *receiver.first_frame.borrow() {
            return Ok(ns);
        }
        if !receiver.running() {
            return Err("the receiver stopped before the first frame".to_string());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("no first frame within its bound".to_string());
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// The receiver's presentations, counted from its trace ring and drained —
/// exact, unlike the snapshot's `presented` counter, which only refreshes
/// every report interval.
fn drain_presentations(receiver: &ReceiverHandle) -> u64 {
    receiver.drain_traces().len() as u64
}

/// Stops both pipelines with bounded joins.
async fn stop_pipelines(receiver: ReceiverHandle, sender: SenderHandle) {
    receiver.stop();
    sender.stop();
    let _ = tokio::time::timeout(PIPELINE_BOUND, async {
        let _ = sender.join().await;
        let _ = receiver.join().await;
    })
    .await;
}

/// Awaits the accept task and takes the session; a prompt that ran (the
/// trusted rung failed to admit the registered key) is a failed round.
async fn collect_session(
    accept: tokio::task::JoinHandle<Result<AcceptOutcome, AcceptError>>,
    prompts: &AtomicU64,
) -> Result<Arc<ControlledSession>, String> {
    let outcome = accept
        .await
        .map_err(|e| format!("the accept task failed: {e}"))?
        .map_err(|e| format!("the accept round failed: {e}"))?;
    if prompts.load(Ordering::SeqCst) > 0 {
        return Err(
            "the ladder reached the prompt: the trusted rung did not admit \
             the controller's registered key"
                .to_string(),
        );
    }
    match outcome {
        AcceptOutcome::Session(session) => Ok(Arc::new(session)),
        other => Err(format!("expected a session, got {other:?}")),
    }
}

/// One round's fresh world: the in-process server (tempdir database, relay
/// off), the impaired link, both endpoints, the directory clients and the
/// registrations.
struct RoundBench {
    /// Dropped last: the server's database lives here.
    _dir: tempfile::TempDir,
    server: RunningServer,
    network: Arc<ImpairNetwork>,
    controlled: NodeEndpoint,
    controller: NodeEndpoint,
    controller_secret: SecretKey,
    controller_dir: HttpDirectory,
    controlled_public: PublicKey,
    controlled_short_id: String,
}

impl RoundBench {
    async fn start() -> Result<Self, String> {
        let dir = tempfile::tempdir().map_err(|e| format!("temp dir: {e}"))?;
        let bind: std::net::SocketAddr = "127.0.0.1:0"
            .parse()
            .map_err(|e| format!("the loopback bind: {e}"))?;
        let (server, _first_run_code) = run_api(ServerOpts {
            http_bind: bind,
            db_path: dir.path().join("directory.db"),
            registration_code: Some(CODE.to_string()),
            relay: None,
            trust_proxy: false,
        })
        .await
        .map_err(|e| format!("the in-process server: {e}"))?;

        let network = ImpairNetwork::new(Profile::CLEAN);
        network.start();
        let controlled_secret = SecretKey::from([1u8; 32]);
        let controller_secret = SecretKey::from([2u8; 32]);
        let controlled = endpoint_on(&network, controlled_secret.clone(), true).await;
        let controller = endpoint_on(&network, controller_secret.clone(), false).await;

        let base = format!("http://{}", server.http_addr);
        let controlled_dir =
            HttpDirectory::new(&base, CODE).map_err(|e| format!("the directory client: {e}"))?;
        let controller_dir =
            HttpDirectory::new(&base, CODE).map_err(|e| format!("the directory client: {e}"))?;

        let controlled_short_id = controlled_dir
            .register(&controlled_secret, "bench-controlled", "windows", CODE)
            .await
            .map_err(|e| format!("registering the controlled side: {e}"))?;
        controller_dir
            .register(&controller_secret, "bench-controller", "windows", CODE)
            .await
            .map_err(|e| format!("registering the controller: {e}"))?;
        controlled_dir
            .publish(&controlled_secret, &controlled.addr)
            .await
            .map_err(|e| format!("publishing the controlled address: {e}"))?;

        let controlled_public = controlled_secret.public();
        Ok(Self {
            _dir: dir,
            server,
            network,
            controlled,
            controller,
            controller_secret,
            controller_dir,
            controlled_public,
            controlled_short_id,
        })
    }

    /// Stops the server; the tempdir and the link drop with the struct (the
    /// link's pump thread ends when the network's Arc count hits zero).
    async fn teardown(self) {
        self.server.shutdown().await;
    }
}

/// The hooks: the trusted rung admits exactly the controller's registered
/// key with the CONTROL permission (the brief's auto-accept equivalent);
/// the prompt counts — a prompt that ran is a failed round, never a
/// granted connection.
fn hooks_for(controller_id: EndpointId) -> (AuthHooks, Arc<AtomicU64>) {
    let prompts = Arc::new(AtomicU64::new(0));
    // The plan writes this closure's type inline (the same shape the app's
    // trusted closure has); the allow keeps it verbatim.
    #[allow(clippy::type_complexity)]
    let trusted: Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync> =
        Arc::new(move |id| (*id == controller_id).then_some(permission::CONTROL));
    let prompt: AuthorizerBoxed = {
        let prompts = Arc::clone(&prompts);
        Box::new(move |_request: ConnectRequest| {
            let prompts = Arc::clone(&prompts);
            Box::pin(async move {
                prompts.fetch_add(1, Ordering::SeqCst);
                Decision::Allow(permission::CONTROL)
            }) as Pin<Box<dyn Future<Output = Decision> + Send>>
        })
    };
    (
        AuthHooks {
            trusted,
            password: None,
            prompt: Some(prompt),
        },
        prompts,
    )
}

fn caps() -> Capabilities {
    Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    }
}

/// The controlled side's offer (size is arbitrary: the handshake only
/// negotiates the codec).
fn offer() -> VideoOffer {
    VideoOffer {
        display: DisplayInfo {
            display_id: 0,
            width: 640,
            height: 480,
        },
        codec: Codec::H264,
        width: 640,
        height: 480,
    }
}

/// Passed keep rounds / keep rounds; `None` without keep rounds (`--keep-runs 0`).
fn keep_rate(rounds: &[KeepRound]) -> Option<f64> {
    if rounds.is_empty() {
        return None;
    }
    Some(rounds.iter().filter(|round| round.passed).count() as f64 / rounds.len() as f64)
}

/// Percentile of raw ms values; `None` without samples.
fn percentile(values_ms: &[f64], p: f64) -> Option<f64> {
    let mut samples = Samples::new();
    for value in values_ms {
        samples.push(*value);
    }
    samples.percentile(p)
}

/// A named stage from raw ms values, when there are any.
fn push_stage(stages: &mut Vec<StageStat>, name: &'static str, values_ms: &[f64]) {
    if values_ms.is_empty() {
        return;
    }
    let mut samples = Samples::new();
    for value in values_ms {
        samples.push(*value);
    }
    stages.push(StageStat::new(name, "ms", &samples));
}

/// The `--check` of a directory run, on the report's facts section: the M5
/// in-process floor on the first-frame median and M1's keep-rate floor
/// (skipped by `--keep-runs 0`, which leaves `keep_rate` null). Every miss
/// yields one explanatory line.
pub fn check_directory(report: &Report) -> Result<(), Vec<String>> {
    let extra = report.extra.as_ref().ok_or_else(|| {
        vec!["the report carries no directory section: cannot judge any floor".to_string()]
    })?;
    let mut misses = Vec::new();

    let p50 = extra
        .get("first_frame_p50_ms")
        .and_then(serde_json::Value::as_f64);
    match p50 {
        Some(p50) if p50 <= FIRST_FRAME_P50_MAX_MS => {}
        Some(p50) => misses.push(format!(
            "first_frame_p50_ms {p50:.1} ms exceeds the {FIRST_FRAME_P50_MAX_MS:.1} ms \
             floor (M5's in-process regression floor, {NETWORK_LABEL})"
        )),
        None => misses.push(format!(
            "first_frame_p50_ms missing: cannot compare against the \
             {FIRST_FRAME_P50_MAX_MS:.1} ms floor ({NETWORK_LABEL})"
        )),
    }

    let keep = extra.get("keep_rate").and_then(serde_json::Value::as_f64);
    match keep {
        Some(rate) if rate >= KEEP_RATE_MIN => {}
        Some(rate) => misses.push(format!(
            "keep_rate {rate:.2} is below the {KEEP_RATE_MIN} floor (M1, {NETWORK_LABEL})"
        )),
        // `--keep-runs 0` skips the M1 part: a null keep_rate is no miss.
        None => {}
    }

    if misses.is_empty() {
        Ok(())
    } else {
        Err(misses)
    }
}

#[cfg(test)]
mod tests {
    use super::{KEEP_RATE_MIN, check_directory};
    use crate::report::{Report, write_json};
    use serde_json::json;
    use yq_core::stats::{Samples, StageStat};

    fn directory_report(extra: serde_json::Value) -> Report {
        let mut samples = Samples::new();
        samples.push(1.0);
        Report {
            title: "directory test".into(),
            env: serde_json::Value::Null,
            network_label: super::NETWORK_LABEL.to_string(),
            stages: vec![StageStat::new("first_frame_ms", "ms", &samples)],
            notes: vec![],
            extra: Some(extra),
        }
    }

    /// A good run passes both floors; the M5 miss and the M1 miss each
    /// produce their own line.
    #[test]
    fn the_directory_check_passes_at_the_floors_and_fails_below_them() {
        let good = directory_report(json!({
            "first_frame_p50_ms": 5.0,
            "keep_rate": 1.0,
        }));
        assert_eq!(check_directory(&good), Ok(()));

        let slow = directory_report(json!({
            "first_frame_p50_ms": 501.0,
            "keep_rate": 1.0,
        }));
        let misses = check_directory(&slow).unwrap_err();
        assert_eq!(misses.len(), 1, "{misses:?}");
        assert!(misses[0].contains("first_frame_p50_ms"), "{misses:?}");

        let dropped = directory_report(json!({
            "first_frame_p50_ms": 5.0,
            "keep_rate": 0.5,
        }));
        let misses = check_directory(&dropped).unwrap_err();
        assert_eq!(misses.len(), 1, "{misses:?}");
        assert!(misses[0].contains("keep_rate"), "{misses:?}");

        let both = directory_report(json!({
            "first_frame_p50_ms": 900.0,
            "keep_rate": 0.0,
        }));
        assert_eq!(check_directory(&both).unwrap_err().len(), 2);
    }

    /// `--keep-runs 0` skips the M1 part: a null keep_rate is no miss, but
    /// the M5 floor still judges; a missing number misses; a report with no
    /// section misses entirely.
    #[test]
    fn the_keep_gate_is_skipped_when_the_keep_rate_is_null() {
        let no_keep = directory_report(json!({ "first_frame_p50_ms": 5.0 }));
        assert_eq!(check_directory(&no_keep), Ok(()));

        let no_section = directory_report(json!({}));
        let misses = check_directory(&no_section).unwrap_err();
        assert_eq!(misses.len(), 1, "{misses:?}");
        assert!(misses[0].contains("missing"), "{misses:?}");

        let no_extra = Report {
            title: "directory test".into(),
            env: serde_json::Value::Null,
            network_label: super::NETWORK_LABEL.to_string(),
            stages: vec![],
            notes: vec![],
            extra: None,
        };
        assert!(check_directory(&no_extra).is_err());
    }

    /// The floors are the documented ones (the M5 floor tightened to the
    /// first formal run's measurement; see the constant's doc).
    #[test]
    fn the_floor_constants_are_the_documented_ones() {
        assert_eq!(super::FIRST_FRAME_P50_MAX_MS, 10.0);
        assert_eq!(KEEP_RATE_MIN, 0.99);
        assert_eq!(super::NETWORK_LABEL, "in-process-loopback");
    }

    /// The report's `write_json` is reused unchanged: a facts section round
    /// trips through it with the numbers the gate reads.
    #[test]
    fn the_report_round_trips_through_write_json() {
        let dir = tempfile::tempdir().expect("test: temp dir");
        let path = dir.path().join("report.json");
        let report = directory_report(json!({
            "first_frame_p50_ms": 5.0,
            "keep_rate": 1.0,
        }));
        write_json(&path, &report).expect("test: the report writes");
        let text = std::fs::read_to_string(&path).expect("test: the file");
        let json: serde_json::Value = serde_json::from_str(&text).expect("test: valid json");
        assert_eq!(json["network_label"], "in-process-loopback");
        assert_eq!(json["extra"]["keep_rate"], 1.0);
    }
}
