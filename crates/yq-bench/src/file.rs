//! The `file` scenario (Task 12): the command and the gate behind the
//! design's M3 — the file transfer's throughput against the link's
//! bandwidth, at least 90%.
//!
//! Two scenarios. With `--cap-mbps N` the run is one process over the
//! testutil link's [`Profile::capped`] (the weak-net scenario's shape): the
//! feature bit announced on both ends, `size_mb` MiB across the capped
//! link, throughput sampled every second, `network_label =
//! "in-process-capped"` — no window, no desktop capture, no child process.
//! Without the cap the two-process loopback scenario runs: the parent
//! spawns the hidden `_file_controlled` / `_file_controller` children (the
//! stream scenario's skeleton — one executable, a ticket file, bounded
//! waits, a child guard), the controller child sends a deterministic
//! synthetic file, the controlled child receives it into a temp directory,
//! the controller side's samples land in its intermediate report, and the
//! parent reassembles the final JSON with `network_label = "loopback"` —
//! recorded, never gated: loopback has no "link bandwidth" to divide by,
//! so `--check` without `--cap-mbps` is an error before anything runs.
//!
//! Nothing here is run as a measurement by the tests:
//! `tests/file_cli.rs` parses the command line and judges synthetic
//! reports. The real loopback number is recorded as owed (the plan's
//! 留给正式测量的清单). Scratch files live under the system temp dir in
//! the scenario's own sub-directory and are removed when the run ends;
//! the only file written outside them is the report `--out` names.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use yq_core::file::{FileEngine, FileEngineConfig, FileTransport, TransferState};
use yq_core::protocol::{Capabilities, Codec, DisplayInfo, permission};
use yq_core::stats::{Samples, StageStat};
use yq_core::ticket::{TICKET_TTL, Ticket, generate_token, new_ticket};
use yq_core::transport::CongestionControl;
use yq_core::transport::controlled::{
    AcceptError, AcceptOutcome, ControlledSession, Incoming, VideoOffer, accept_controller,
};
use yq_core::transport::controller::{ControllerSession, connect_controller};
use yq_core::transport::impair::Profile;
use yq_core::transport::{EndpointConfig, NodeEndpoint, RelayOpt, build_endpoint};

use crate::FileChildArgs;
use crate::report::{NETWORK_LABEL, Report, collect_env, write_json};
use crate::stream::{
    CHILD_GRACE, ChildGuard, WorkDirGuard, child_notes, create_parent_dirs, ensure_success,
    keep_stages, load_note, parse_report_json, resolve_bench_exe,
};

/// The capped link's seed: the same seed makes the same shaping decisions
/// (the weak-net scenario's default is 7; `FileOpts` carries no seed of its
/// own, so the scenario's number is fixed and repeatable).
const CAP_SEED: u64 = 7;

/// The bound on waiting for a peer at the start of a child role: the
/// ticket/connect handshake gets `--seconds` plus this much margin.
const HANDSHAKE_MARGIN: Duration = Duration::from_secs(60);

/// The bound on the transfer itself, past [`transfer_bound_secs`]: a loop
/// that outlives its estimate by two minutes is a failed run, not a hang.
const TRANSFER_MARGIN: Duration = Duration::from_secs(120);

/// Maximum wait for the peer's async `Features` message to announce
/// `FEATURE_FILE_TRANSFER` before constructing `FileEngine`.
const FEATURE_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const FEATURE_WAIT_POLL: Duration = Duration::from_millis(20);

async fn wait_for_file_transfer_feature(
    has_feature: impl FnMut() -> bool,
    side: &str,
) -> Result<(), String> {
    wait_for_file_transfer_feature_with(has_feature, side, FEATURE_WAIT_TIMEOUT, FEATURE_WAIT_POLL)
        .await
}

async fn wait_for_file_transfer_feature_with(
    mut has_feature: impl FnMut() -> bool,
    side: &str,
    timeout: Duration,
    poll: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if has_feature() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{side}: peer did not announce FEATURE_FILE_TRANSFER within {} ms",
                timeout.as_millis()
            ));
        }
        tokio::time::sleep(poll).await;
    }
}

/// One `file` invocation's options; `FileArgs` (the clap half) lives in
/// `lib.rs` next to the other subcommand args.
#[derive(Debug, Clone)]
pub struct FileOpts {
    /// Sampling window of the report (`--seconds`, default 10); the
    /// transfer itself runs to completion — the gate has nothing to judge
    /// on an unfinished file — inside [`transfer_bound_secs`]'s bound.
    pub seconds: u64,
    /// The synthetic file's size in MiB (`--size-mb`, default 256).
    pub size_mb: u64,
    /// The capped link's rate in Mbps (`--cap-mbps`); `None` selects the
    /// two-process loopback scenario, which is recorded without a gate.
    pub cap_mbps: Option<u64>,
    /// Report file (`--out`).
    pub out: PathBuf,
    /// Judge the M3 gate (`--check`); without `--cap-mbps` this is an
    /// error before the scenario runs.
    pub check: bool,
}

/// Runs one `file` measurement and writes the report to `opts.out`. No
/// printing (the caller owns the table). Nothing of this is exercised by
/// the tests: the tests parse and judge, they never run a scenario.
pub fn run_file(opts: &FileOpts) -> Result<Report, String> {
    match opts.cap_mbps {
        Some(cap) => run_capped(opts, cap),
        None => run_two_process(opts),
    }
}

/// The M3 gate on a capped run's report: the `throughput_mbps` stage's p50
/// reaches at least 90% of the cap, and the transfer actually completed —
/// a report whose bytes fall short of `size_mb` MiB has no gate to judge.
/// One explanatory line per miss; `Ok(())` only when everything holds.
pub fn check_file(report: &Report, cap_mbps: u64) -> Result<(), Vec<String>> {
    let mut misses = Vec::new();
    let p50 = report
        .stages
        .iter()
        .find(|stage| stage.name == "throughput_mbps")
        .and_then(|stage| stage.p50);
    if p50.is_none() {
        misses.push("the report has no throughput_mbps stage: no measurement happened".to_string());
    }
    let extra = report.extra.as_ref();
    let expected_bytes = extra
        .and_then(|extra| extra.get("size_mb"))
        .and_then(serde_json::Value::as_u64)
        .map(|size_mb| size_mb * 1024 * 1024);
    let bytes = extra
        .and_then(|extra| extra.get("bytes"))
        .and_then(serde_json::Value::as_u64);
    match (bytes, expected_bytes) {
        (Some(bytes), Some(expected)) if bytes >= expected => {}
        (Some(bytes), expected) => misses.push(format!(
            "the transfer did not complete: {bytes} bytes received{}, a report \
             without the full file has no gate to judge",
            expected
                .map(|expected| format!(" of {expected}"))
                .unwrap_or_default(),
        )),
        (None, _) => {
            misses.push("the report carries no bytes total: nothing was measured".to_string())
        }
    }
    if let Some(p50) = p50 {
        let line = 0.9 * cap_mbps as f64;
        if p50 + 1e-9 < line {
            misses.push(format!(
                "throughput p50 {p50:.1} Mbps is below the M3 gate {line:.1} Mbps \
                 (90% of the {cap_mbps} Mbps cap)"
            ));
        }
    }
    if misses.is_empty() {
        Ok(())
    } else {
        Err(misses)
    }
}

/// The in-process capped scenario (the weak-net shape): one process, the
/// testutil link, both engines, `size_mb` MiB across the capped link,
/// sampled every second until the file lands.
fn run_capped(opts: &FileOpts, cap: u64) -> Result<Report, String> {
    if cap == 0 {
        return Err("--cap-mbps must be > 0".to_string());
    }
    let load = load_note(false);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    let run = rt.block_on(capped_pipelines(opts, cap))?;

    create_parent_dirs(&opts.out)?;
    let mut notes = vec![
        format!("load: {load}"),
        "scenario: in-process capped link (Profile::capped), both engines in \
         this process, no window, no capture — an in-process number, never \
         compared with cross-network figures"
            .to_string(),
        format!(
            "transferred {} bytes of {} expected bytes in {} one-second samples",
            run.bytes,
            opts.size_mb * 1024 * 1024,
            run.samples.len(),
        ),
    ];
    if !run.done {
        notes.push(
            "the transfer did not complete within the bound: this \
             report holds what was measured, and --check judges it a miss"
                .to_string(),
        );
    }
    let mut samples = Samples::new();
    for sample in &run.samples {
        samples.push(*sample);
    }
    let stages = if run.samples.is_empty() {
        Vec::new()
    } else {
        vec![StageStat::new("throughput_mbps", "Mbps", &samples)]
    };
    let report = Report {
        title: format!(
            "file {} MiB in-process capped {cap} Mbps, {} s",
            opts.size_mb, opts.seconds
        ),
        env: collect_env(),
        network_label: "in-process-capped".to_string(),
        stages,
        notes,
        extra: Some(json!({
            "bytes": run.bytes,
            "seconds": run.samples.len(),
            "cap_mbps": cap,
            "size_mb": opts.size_mb,
        })),
    };
    write_json(&opts.out, &report).map_err(|e| format!("writing {}: {e}", opts.out.display()))?;
    Ok(report)
}

/// What one capped run collected before it is dressed into a report.
struct CappedRun {
    /// Throughput per one-second sample, Mbps.
    samples: Vec<f64>,
    /// Bytes the receiver's sink covered when the sampling stopped.
    bytes: u64,
    /// Whether the transfer reached `Done` (hash verified, published).
    done: bool,
}

/// The capped run's pipelines: the pair on the link, both engines, the
/// offer, the per-second sampling, and the stop.
async fn capped_pipelines(opts: &FileOpts, cap: u64) -> Result<CappedRun, String> {
    // 特性位随 our_features 在握手上宣告（Task 8 起），CONTROL 授予由
    // `connected_pair_on_with_grant` 给到；引擎的构造闸照产品的推导镜像。
    let (controlled, controller, network) = tokio::time::timeout(Duration::from_secs(30), async {
        yq_core::testutil::connected_pair_on_with_grant(
            Profile::capped(cap, CAP_SEED),
            CongestionControl::default(),
            permission::CONTROL,
        )
        .await
    })
    .await
    .map_err(|_| "the capped pair did not come up within 30 s".to_string())?;

    // 场景的临时目录：源文件与接收目录都在它下面，跑完删除。
    let work = WorkDirGuard::create()?;
    let receive = work.path().join("receive");
    std::fs::create_dir_all(&receive)
        .map_err(|e| format!("creating {}: {e}", receive.display()))?;
    let source_path = work.path().join(format!("bench-{}mib.bin", opts.size_mb));
    write_synthetic_file(&source_path, opts.size_mb)?;

    let (c_engine, c_pumps) = attach_controller_engine(&controller, &receive).await?;
    let (r_engine, r_pumps) = attach_controlled_engine(&controlled, &receive).await?;

    let id = tokio::time::timeout(Duration::from_secs(30), c_engine.offer(source_path.clone()))
        .await
        .map_err(|_| "the offer did not go out within 30 s".to_string())?
        .map_err(|e| format!("offering the synthetic file: {e}"))?;

    let bound = transfer_bound_secs(opts.seconds, opts.size_mb, Some(cap));
    let (samples, bytes, done) = sample_transfer(&r_engine, id, bound).await;

    for pump in c_pumps.iter().chain(r_pumps.iter()) {
        pump.abort();
    }
    drop(c_engine);
    drop(r_engine);
    drop(network);
    Ok(CappedRun {
        samples,
        bytes,
        done,
    })
}

/// The transfer's outer bound in seconds: the file needs
/// `size / cap` seconds on a capped link (three times over, plus a fixed
/// margin for the hash reads); `seconds` alone can never bound it — the
/// plan's own example (256 MiB at 100 Mbps) needs about 21 s.
fn transfer_bound_secs(seconds: u64, size_mb: u64, cap_mbps: Option<u64>) -> u64 {
    let estimate = match cap_mbps {
        Some(cap) => size_mb as f64 * 8.0 * 1_048_576.0 / (cap as f64 * 1_000_000.0),
        None => 0.0,
    };
    let bound = if estimate > 0.0 {
        estimate * 3.0 + 30.0
    } else {
        seconds as f64 + 30.0
    };
    (bound.max(seconds as f64)) as u64
}

/// Samples the receiver's `done` once a second until the transfer is done
/// or the bound passes; each sample is the bytes that landed in that
/// second, in Mbps. Returns the samples, the final bytes, and whether the
/// transfer completed.
async fn sample_transfer(
    engine: &Arc<FileEngine>,
    id: [u8; 16],
    bound_secs: u64,
) -> (Vec<f64>, u64, bool) {
    let start = Instant::now();
    let mut samples = Vec::new();
    let mut previous = 0u64;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (done, state) = view_of(engine, id);
        samples.push((done.saturating_sub(previous)) as f64 * 8.0 / 1_000_000.0);
        previous = done;
        if state == TransferState::Done {
            return (samples, done, true);
        }
        if state == TransferState::Failed {
            return (samples, done, false);
        }
        if start.elapsed() >= Duration::from_secs(bound_secs) {
            return (samples, done, false);
        }
    }
}

/// One transfer's `(bytes covered, state)` from a side's snapshot; a row
/// that is not there (yet) reads as zero bytes and `Waiting`.
fn view_of(engine: &Arc<FileEngine>, id: [u8; 16]) -> (u64, TransferState) {
    engine
        .snapshot()
        .iter()
        .find(|view| view.id == id)
        .map(|view| (view.done, view.state))
        .unwrap_or((0, TransferState::Waiting))
}

/// Writes the deterministic synthetic file: one 1 MiB block of the
/// `(i % 251)` pattern repeated `size_mb` times — the file is the same on
/// every run, and no more than a block sits in memory at a time. Returns
/// the byte count.
fn write_synthetic_file(path: &Path, size_mb: u64) -> Result<u64, String> {
    use std::io::Write as _;
    let block: Vec<u8> = (0..(1024 * 1024)).map(|i| (i % 251) as u8).collect();
    let mut file =
        std::fs::File::create(path).map_err(|e| format!("creating {}: {e}", path.display()))?;
    for _ in 0..size_mb {
        file.write_all(&block)
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
    }
    file.flush()
        .map_err(|e| format!("flushing {}: {e}", path.display()))?;
    Ok(size_mb * 1024 * 1024)
}

/// The controller-side engine and its two pumps (control subscription →
/// `on_control`, `next_file_stream` → `on_stream`), the file engine tests'
/// assembly shape. `receive_dir` doubles as the browse root; nothing
/// browses here, but the config wants an absolute path.
async fn attach_controller_engine(
    session: &Arc<ControllerSession>,
    receive_dir: &Path,
) -> Result<(Arc<FileEngine>, Vec<tokio::task::JoinHandle<()>>), String> {
    wait_for_file_transfer_feature(
        || {
            session
                .peer_features()
                .has(yq_core::protocol::FEATURE_FILE_TRANSFER)
        },
        "controller",
    )
    .await?;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(64);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.to_path_buf(),
        browse_root: receive_dir.to_path_buf(),
        granted_control: true,
    };
    // FileEngine::new hands back an Arc already.
    let engine = FileEngine::new(
        Arc::new(Arc::clone(session)) as Arc<dyn FileTransport>,
        session.peer_features(),
        cfg,
        events_tx,
    )
    .map_err(|e| format!("building the controller side's engine: {e}"))?;
    let mut pumps = Vec::new();
    {
        let engine = Arc::clone(&engine);
        let mut control = session.subscribe_control();
        pumps.push(tokio::spawn(async move {
            loop {
                match control.recv().await {
                    Ok(msg) => engine.on_control(&msg),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!(n, "the file scenario's control pump fell behind")
                    }
                    Err(_) => break,
                }
            }
        }));
    }
    {
        let engine = Arc::clone(&engine);
        let session = Arc::clone(session);
        pumps.push(tokio::spawn(async move {
            while let Some(recv) = session.next_file_stream().await {
                engine.on_stream(recv);
            }
        }));
    }
    // The events channel is drained so its try_sends never drop an Update
    // that carries a transfer's final state; the events themselves are
    // discarded — the snapshot is the truth the sampler reads.
    pumps.push(tokio::spawn(async move {
        while events_rx.recv().await.is_some() {}
    }));
    Ok((engine, pumps))
}

/// The controlled-side engine and its two pumps (control subscription →
/// `on_control`, `next_incoming`'s `Incoming::File` arm → `on_stream`).
async fn attach_controlled_engine(
    session: &Arc<ControlledSession>,
    receive_dir: &Path,
) -> Result<(Arc<FileEngine>, Vec<tokio::task::JoinHandle<()>>), String> {
    wait_for_file_transfer_feature(
        || {
            session
                .peer_features()
                .has(yq_core::protocol::FEATURE_FILE_TRANSFER)
        },
        "controlled",
    )
    .await?;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(64);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.to_path_buf(),
        browse_root: receive_dir.to_path_buf(),
        granted_control: true,
    };
    // FileEngine::new hands back an Arc already.
    let engine = FileEngine::new(
        Arc::new(Arc::clone(session)) as Arc<dyn FileTransport>,
        session.peer_features(),
        cfg,
        events_tx,
    )
    .map_err(|e| format!("building the controlled side's engine: {e}"))?;
    let mut pumps = Vec::new();
    {
        let engine = Arc::clone(&engine);
        let mut control = session.subscribe_control();
        pumps.push(tokio::spawn(async move {
            loop {
                match control.recv().await {
                    Ok(msg) => engine.on_control(&msg),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!(n, "the file scenario's control pump fell behind")
                    }
                    Err(_) => break,
                }
            }
        }));
    }
    {
        let engine = Arc::clone(&engine);
        let session = Arc::clone(session);
        pumps.push(tokio::spawn(async move {
            loop {
                match session.next_incoming().await {
                    Ok(Some(Incoming::File(recv))) => engine.on_stream(recv),
                    Ok(Some(_)) => continue,
                    Ok(None) | Err(_) => break,
                }
            }
        }));
    }
    pumps.push(tokio::spawn(async move {
        while events_rx.recv().await.is_some() {}
    }));
    Ok((engine, pumps))
}

/// The two-process loopback scenario (the stream scenario's skeleton): the
/// parent spawns the two hidden children over a ticket file, waits for both
/// under a hard cap, reassembles the controller child's intermediate report
/// and writes the final JSON. Recorded, never gated.
fn run_two_process(opts: &FileOpts) -> Result<Report, String> {
    let load = load_note(false);
    let bench_exe = resolve_bench_exe()?;
    let work = WorkDirGuard::create()?;
    let ticket = work.path().join("ticket.txt");
    let child_report = work.path().join("controller-report.json");
    create_parent_dirs(&opts.out)?;

    let child_args = FileChildArgs {
        ticket_file: ticket,
        seconds: opts.seconds,
        size_mb: opts.size_mb,
        report: Some(child_report.clone()),
    };
    // 上限：估算传输时间的四倍再加一分钟——回环的 256 MiB 在几秒到十几秒
    // 之间，慢机器上有界，快机器上绰绰有余。
    let wait_cap =
        Duration::from_secs(4 * transfer_bound_secs(opts.seconds, opts.size_mb, None) + 60);
    let mut children = ChildGuard::default();

    let mut controlled_cmd = file_controlled_command(&bench_exe, &child_args)?;
    children.spawn(&mut controlled_cmd)?;
    std::thread::sleep(CHILD_GRACE);
    let mut controller_cmd = file_controller_command(&bench_exe, &child_args)?;
    children.spawn(&mut controller_cmd)?;

    let status = children.wait_taken(wait_cap, "the controller child")?;
    ensure_success(status, "the controller child")?;
    let status = children.wait_taken(wait_cap, "the controlled child")?;
    ensure_success(status, "the controlled child")?;

    let text = std::fs::read_to_string(&child_report)
        .map_err(|e| format!("reading {}: {e}", child_report.display()))?;
    let child = parse_report_json(&text)?;
    let mut notes = child_notes(&child)?;
    notes.insert(0, format!("load: {load}"));
    notes.push(
        "scenario: two-process loopback — recorded, not gated: loopback has \
         no link bandwidth to divide a percentage of"
            .to_string(),
    );
    let report = Report {
        title: format!(
            "file {} MiB loopback two-process, {} s",
            opts.size_mb, opts.seconds
        ),
        env: child.get("env").cloned().unwrap_or(serde_json::Value::Null),
        network_label: NETWORK_LABEL.to_string(),
        stages: keep_stages(&child, &["throughput_mbps"])?,
        notes,
        extra: child.get("extra").cloned(),
    };
    write_json(&opts.out, &report).map_err(|e| format!("writing {}: {e}", opts.out.display()))?;
    Ok(report)
}

/// Builds the `_file_controlled` child command line (stdout/stderr
/// inherited: the child logs go to stderr, this process's stdout keeps the
/// table).
fn file_controlled_command(
    bench_exe: &Path,
    args: &FileChildArgs,
) -> Result<ProcessCommand, String> {
    let mut cmd = ProcessCommand::new(bench_exe);
    cmd.args(["_file_controlled", "--ticket-file"])
        .arg(&args.ticket_file)
        .args(["--seconds", &args.seconds.to_string()])
        .args(["--size-mb", &args.size_mb.to_string()])
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    Ok(cmd)
}

/// Builds the `_file_controller` child command line; the intermediate
/// report lands at `--report` and the parent reassembles it.
fn file_controller_command(
    bench_exe: &Path,
    args: &FileChildArgs,
) -> Result<ProcessCommand, String> {
    let mut cmd = ProcessCommand::new(bench_exe);
    cmd.args(["_file_controller", "--ticket-file"])
        .arg(&args.ticket_file)
        .args(["--seconds", &args.seconds.to_string()])
        .args(["--size-mb", &args.size_mb.to_string()])
        .args(["--report"])
        .arg(
            args.report
                .as_ref()
                .ok_or("missing controller report path")?,
        )
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    Ok(cmd)
}

/// The `_file_controlled` child role: publishes a connection ticket, waits
/// for the controller, and receives the peer's offer into a temp receive
/// directory until the file lands (or the bound passes). Logs go to stderr
/// only; the role writes no report.
pub fn run_file_controlled(args: FileChildArgs) -> Result<(), String> {
    crate::install_child_tracing();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    rt.block_on(file_controlled_session(args))
}

async fn file_controlled_session(args: FileChildArgs) -> Result<(), String> {
    let bind = "127.0.0.1:0"
        .parse()
        .map_err(|e| format!("parsing the loopback bind address: {e}"))?;
    let node = build_endpoint(&EndpointConfig {
        relay: RelayOpt::Disabled,
        bind: Some(bind),
        accept: true,
        secret_key: None,
        cc: Default::default(),
    })
    .await
    .map_err(|e| format!("building the endpoint: {e}"))?;
    // 评审 A-M3 的收尾纪律：先算出结果，再关端点，最后交回。
    #[allow(clippy::let_and_return)] // the deliberate "teardown, then return" shape
    let outcome = file_controlled_accept(&node, args).await;
    crate::close_endpoint(&node).await;
    outcome
}

async fn file_controlled_accept(node: &NodeEndpoint, args: FileChildArgs) -> Result<(), String> {
    let work = WorkDirGuard::create()?;
    let receive = work.path().join("receive");
    std::fs::create_dir_all(&receive)
        .map_err(|e| format!("creating {}: {e}", receive.display()))?;

    let token = publish_ticket(node, &args.ticket_file)?;
    tracing::info!("waiting for the controller to connect");
    let deadline = Instant::now() + Duration::from_secs(args.seconds) + HANDSHAKE_MARGIN;
    let session = loop {
        if Instant::now() >= deadline {
            return Err("no controller connected before the deadline".to_string());
        }
        match accept_controller(node, token, file_pair_offer(), false).await {
            Ok(AcceptOutcome::Session(session)) => break session,
            Ok(AcceptOutcome::Busy) => {
                return Err("the controller was told the bench is busy".to_string());
            }
            Ok(AcceptOutcome::Rejected(reason)) => {
                return Err(format!("the controller was rejected: {reason:?}"));
            }
            // iroh 的握手只在 accept() 被轮询时推进：超时回到循环里继续等。
            Err(AcceptError::Timeout) => continue,
            Err(e) => return Err(format!("accepting the controller: {e}")),
        }
    };
    // 票据的使命已结束：删掉（在 WorkDirGuard 的目录之外，父进程的名字）。
    match std::fs::remove_file(&args.ticket_file) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(error = %e, "removing the used ticket failed"),
    }

    let session = Arc::new(session);
    let (engine, pumps) = attach_controlled_engine(&session, &receive).await?;
    let bound = transfer_bound_secs(args.seconds, args.size_mb, None) + TRANSFER_MARGIN.as_secs();
    // 收完为止：等最后一条传输到 Done（哈希校验过、落了盘），或到界。
    let start = Instant::now();
    let outcome = loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let states: Vec<TransferState> = engine.snapshot().iter().map(|view| view.state).collect();
        if states.contains(&TransferState::Done) {
            break Ok(());
        }
        if states.contains(&TransferState::Failed) {
            break Err(format!("the file transfer failed (states {states:?})"));
        }
        if start.elapsed() >= Duration::from_secs(bound) {
            break Err(format!(
                "the file did not land within {bound} s (states {states:?})"
            ));
        }
    };
    for pump in pumps {
        pump.abort();
    }
    outcome
}

/// The `_file_controller` child role: waits for the ticket, dials, sends
/// the deterministic synthetic file while sampling throughput every
/// second, and writes the intermediate report the parent reassembles.
pub fn run_file_controller(args: FileChildArgs) -> Result<(), String> {
    crate::install_child_tracing();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    rt.block_on(file_controller_session(args))
}

async fn file_controller_session(args: FileChildArgs) -> Result<(), String> {
    let output = args
        .report
        .as_deref()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or("--report is required for _file_controller")?;
    let ticket_text = wait_for_ticket(&args.ticket_file, HANDSHAKE_MARGIN)?;
    let ticket = Ticket::decode_from_string(&ticket_text)
        .map_err(|e| format!("decoding the ticket: {e}"))?;
    let node = build_endpoint(&EndpointConfig {
        relay: RelayOpt::Disabled,
        bind: None,
        accept: false,
        secret_key: None,
        cc: Default::default(),
    })
    .await
    .map_err(|e| format!("building the endpoint: {e}"))?;
    #[allow(clippy::let_and_return)] // the deliberate "teardown, then return" shape
    let outcome = file_controller_send(&node, ticket, &args, output).await;
    crate::close_endpoint(&node).await;
    outcome
}

async fn file_controller_send(
    node: &NodeEndpoint,
    ticket: Ticket,
    args: &FileChildArgs,
    output: &Path,
) -> Result<(), String> {
    let caps = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 1920,
        max_height: 1080,
    };
    let deadline = Instant::now() + Duration::from_secs(args.seconds) + HANDSHAKE_MARGIN;
    let session = loop {
        if Instant::now() >= deadline {
            return Err("the controlled side never came up before the deadline".to_string());
        }
        match connect_controller(node, &ticket, caps.clone(), permission::CONTROL, None).await {
            Ok(session) => break Arc::new(session),
            Err(yq_core::transport::controller::ConnectError::Timeout) => continue,
            Err(e) => return Err(format!("connecting: {e:?}")),
        }
    };

    let work = WorkDirGuard::create()?;
    let source_path = work.path().join(format!("bench-{}mib.bin", args.size_mb));
    write_synthetic_file(&source_path, args.size_mb)?;

    let (engine, pumps) = attach_controller_engine(&session, work.path()).await?;
    let id = tokio::time::timeout(Duration::from_secs(30), engine.offer(source_path.clone()))
        .await
        .map_err(|_| "the offer did not go out within 30 s".to_string())?
        .map_err(|e| format!("offering the synthetic file: {e}"))?;

    let bound = transfer_bound_secs(args.seconds, args.size_mb, None) + TRANSFER_MARGIN.as_secs();
    let (samples, bytes, done) = sample_transfer(&engine, id, bound).await;
    for pump in pumps {
        pump.abort();
    }

    let mut stat = Samples::new();
    for sample in &samples {
        stat.push(*sample);
    }
    let stages = if samples.is_empty() {
        Vec::new()
    } else {
        vec![StageStat::new("throughput_mbps", "Mbps", &stat)]
    };
    let report = Report {
        title: format!(
            "file {} MiB loopback two-process, {} s (child)",
            args.size_mb, args.seconds
        ),
        env: collect_env(),
        network_label: NETWORK_LABEL.to_string(),
        stages,
        notes: vec![format!(
            "scenario: two-process loopback; sent {} MiB ({} bytes offered), \
             received {bytes} bytes, complete: {done}",
            args.size_mb,
            args.size_mb * 1024 * 1024,
        )],
        extra: Some(json!({
            "bytes": bytes,
            "seconds": samples.len(),
            "size_mb": args.size_mb,
        })),
    };
    create_parent_dirs(output)?;
    write_json(output, &report).map_err(|e| format!("writing {}: {e}", output.display()))?;
    if done {
        Ok(())
    } else {
        Err(format!(
            "the transfer did not complete within {bound} s: {bytes} of {} bytes",
            args.size_mb * 1024 * 1024,
        ))
    }
}

/// Waits for the ticket file to appear (the parent may spawn this role
/// before the controlled side has published it), reading it atomically
/// complete because the writer renames it into place. Mirrors
/// `controller.rs::wait_for_ticket`, duplicated to keep this file
/// self-contained (the task's Files list names only `lib.rs` besides).
fn wait_for_ticket(path: &Path, cap: Duration) -> Result<String, String> {
    let deadline = Instant::now() + cap;
    loop {
        match std::fs::read_to_string(path) {
            Ok(text) => return Ok(text),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("reading {}: {e}", path.display())),
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the ticket file {} did not appear within {cap:?}",
                path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Publishes a fresh ticket (`.tmp` first, then renamed into place; a stale
/// file is deleted first). Mirrors `controlled.rs::publish_ticket`,
/// duplicated for the same self-containment reason.
fn publish_ticket(node: &NodeEndpoint, path: &Path) -> Result<[u8; 32], String> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!(error = %e, "removing an old ticket failed");
        }
    }
    let token = generate_token().map_err(|e| format!("generating the token: {e}"))?;
    let ticket = new_ticket(node.addr.clone(), token, TICKET_TTL)
        .map_err(|e| format!("creating the ticket: {e}"))?;
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp = Path::new(&tmp_name);
    std::fs::write(tmp, ticket.encode_to_string())
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(tmp, path)
        .map_err(|e| format!("renaming the ticket into place at {}: {e}", path.display()))?;
    Ok(token)
}

/// The handshake's video offer: the file scenario never opens a capture or
/// a window, but the handshake carries one declared offer — a nominal
/// 1280x720 H.264 shape nobody streams (testutil's loopback pair does the
/// same).
fn file_pair_offer() -> VideoOffer {
    VideoOffer {
        display: DisplayInfo {
            display_id: 0,
            width: 1280,
            height: 720,
        },
        codec: Codec::H264,
        width: 1280,
        height: 720,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn wait_for_file_transfer_feature_waits_for_async_arrival() {
        let ready = Arc::new(AtomicBool::new(false));
        let flip = Arc::clone(&ready);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            flip.store(true, Ordering::Release);
        });
        wait_for_file_transfer_feature_with(
            || ready.load(Ordering::Acquire),
            "controller",
            Duration::from_millis(500),
            Duration::from_millis(10),
        )
        .await
        .expect("feature should arrive before timeout");
    }

    #[tokio::test]
    async fn wait_for_file_transfer_feature_errors_on_timeout() {
        let err = wait_for_file_transfer_feature_with(
            || false,
            "controlled",
            Duration::from_millis(40),
            Duration::from_millis(10),
        )
        .await
        .expect_err("must error on timeout");
        assert!(err.contains("FEATURE_FILE_TRANSFER"), "{err}");
    }
}
