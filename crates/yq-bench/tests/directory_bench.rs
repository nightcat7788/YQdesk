//! The directory scenario's test (plan 2A Task 14): the brief's small run —
//! `--runs 2 --keep-runs 1 --cut-secs 1` — exits 0 and its report JSON
//! carries the M5/M1 numbers under the `in-process-loopback` label. The run
//! holds fresh in-process servers, fresh impaired links, one blackout; the
//! whole thing is bounded at 120 s — a hang is a failure, never a wait.

use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use yq_bench::{Cli, Command, DirectoryOpts};
use yq_core::directory::Directory as _;

/// The brief's small run: two first-frame rounds and one keep round at a
/// 1 s cut. Exit 0; the report JSON carries `first_frame_p50_ms`,
/// `keep_rate` and `network_label = "in-process-loopback"`.
#[tokio::test]
async fn a_small_directory_run_returns_zero_and_writes_the_report() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let out = tempfile::tempdir().expect("test: temp dir");
        let report_path = out.path().join("phase2a-directory.json");
        let cli = Cli::parse_from([
            "yq-bench",
            "directory",
            "--runs",
            "2",
            "--keep-runs",
            "1",
            "--cut-secs",
            "1",
            "--report",
            report_path.to_str().expect("test: utf-8 temp path"),
        ]);
        let Command::Directory(args) = cli.command else {
            panic!("the directory subcommand should parse into Command::Directory");
        };
        let report_path = report_path.clone();
        let code =
            tokio::task::spawn_blocking(move || yq_bench::run_command(Command::Directory(args)))
                .await
                .expect("test: the bench thread panicked");
        assert_eq!(code, Ok(0), "the small directory run must exit 0");
        let text = std::fs::read_to_string(&report_path).expect("test: the report file");
        let json: serde_json::Value = serde_json::from_str(&text).expect("test: valid JSON");
        assert_eq!(
            json["network_label"], "in-process-loopback",
            "the in-process numbers carry the loopback label"
        );
        let p50 = json["extra"]["first_frame_p50_ms"]
            .as_f64()
            .expect("first_frame_p50_ms is a number");
        assert!(p50 > 0.0, "a measured median, not a placeholder: {p50}");
        let keep_rate = json["extra"]["keep_rate"]
            .as_f64()
            .expect("keep_rate is a number");
        assert_eq!(
            keep_rate, 1.0,
            "in-process, the session survives the 1 s blackout: keep_rate 1.0"
        );
    })
    .await
    .expect("test: the directory run did not finish within its 120 s bound");
}

/// The CLI defaults are the brief's command line: 20 runs, 20 keep rounds,
/// the 8 s cut (under the design's 10 s), and the phase2a report path.
#[test]
fn directory_defaults_match_the_brief() {
    let cli = Cli::parse_from(["yq-bench", "directory"]);
    let Command::Directory(args) = cli.command else {
        panic!("the directory subcommand should parse into Command::Directory");
    };
    let opts = DirectoryOpts::from(args);
    assert_eq!(opts.runs, 20);
    assert_eq!(opts.keep_runs, 20);
    assert_eq!(opts.cut_secs, 8);
    assert!(!opts.check, "--check defaults to off");
    assert_eq!(
        opts.report,
        PathBuf::from("docs/bench/reports/phase2a-directory.json")
    );
}

/// `--keep-runs 0` skips the M1 part: it parses, and the opts carry it.
#[test]
fn keep_runs_zero_parses() {
    let cli = Cli::parse_from(["yq-bench", "directory", "--runs", "3", "--keep-runs", "0"]);
    let Command::Directory(args) = cli.command else {
        panic!("the directory subcommand should parse into Command::Directory");
    };
    let opts = DirectoryOpts::from(args);
    assert_eq!(opts.runs, 3);
    assert_eq!(opts.keep_runs, 0);
}

/// The real cross-network first frame (design section 8's M5, the real
/// judgment the `in-process-loopback` numbers above only stand in for).
/// Written for the formal measurement, never run by the gates or CI — the
/// gates never pass `--ignored` — and only ever run by a person with the
/// deployment up:
///
/// - `YQ_BENCH_SERVER_URL`: the deployed yq-server's base URL;
/// - `YQ_BENCH_REGISTRATION_CODE`: that server's registration code (never
///   printed);
/// - `YQ_BENCH_PEER_SHORT_ID`: the controlled machine's nine-digit short ID,
///   registered and online on that server;
/// - `YQ_BENCH_PEER_CODE` (optional): the controlled machine's access code
///   when it verifies one (never printed).
///
/// Procedure: the product path end to end over the real network — register
/// this identity on the deployed server, look the peer up by short ID,
/// connect through `connect_controller_addr` (the access code proven when
/// the peer demands one), read the peer's first frame. Twenty fresh
/// connections; the median must satisfy M5's absolute judgment — p50 ≤
/// 500 ms and p95 ≤ 1.5 s — NOT the in-process floor the scenario above
/// carries.
#[test]
#[ignore = "需要部署好的 yq-server 与第二台在线的 Windows 电脑（YQ_BENCH_SERVER_URL / YQ_BENCH_REGISTRATION_CODE / YQ_BENCH_PEER_SHORT_ID，对端要访问码时再加 YQ_BENCH_PEER_CODE）"]
fn a_first_frame_over_the_internet() {
    let required_env = |name: &str| {
        std::env::var(name).unwrap_or_else(|_| {
            panic!(
                "{name} is not set: this is the real cross-network M5 \
                 measurement — it needs YQ_BENCH_SERVER_URL, \
                 YQ_BENCH_REGISTRATION_CODE and YQ_BENCH_PEER_SHORT_ID \
                 (plus YQ_BENCH_PEER_CODE when the peer verifies an access \
                 code)"
            )
        })
    };
    let server_url = required_env("YQ_BENCH_SERVER_URL");
    let registration_code = required_env("YQ_BENCH_REGISTRATION_CODE");
    let peer_short_id = required_env("YQ_BENCH_PEER_SHORT_ID");
    let peer_code = std::env::var("YQ_BENCH_PEER_CODE").ok();

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the test runtime")
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(600), async {
                // A real endpoint on the machine's own interfaces — this test
                // leaves loopback and runs only when a person passes --ignored
                // with the deployment up.
                let node =
                    yq_core::transport::build_endpoint(&yq_core::transport::EndpointConfig {
                        bind: Some("0.0.0.0:0".parse().expect("0.0.0.0:0 parses")),
                        ..Default::default()
                    })
                    .await
                    .expect("binding the real endpoint");
                let directory =
                    yq_core::directory::HttpDirectory::new(&server_url, &registration_code)
                        .expect("the directory client");
                let secret = iroh::SecretKey::generate();

                // The product's own first step: this machine is on the server.
                directory
                    .register(&secret, "bench-controller", "windows", &registration_code)
                    .await
                    .expect("registering on the deployed server failed");

                let mut samples = yq_core::stats::Samples::new();
                for run in 0..20 {
                    let reply = directory
                        .lookup(&secret, &peer_short_id)
                        .await
                        .unwrap_or_else(|e| panic!("run {run}: the lookup failed: {e}"));
                    let addr = reply.endpoint_addr.unwrap_or_else(|| {
                        panic!("run {run}: the peer {peer_short_id} is offline on the server")
                    });
                    let password = peer_code.as_deref().map(|code| {
                        yq_core::transport::controller::PasswordInput::new(code.to_string())
                    });
                    let started = std::time::Instant::now();
                    let session = yq_core::transport::controller::connect_controller_addr(
                        &node,
                        &addr,
                        yq_core::protocol::Capabilities {
                            codecs: vec![yq_core::protocol::Codec::H264.as_u8()],
                            max_width: 3840,
                            max_height: 2160,
                        },
                        yq_core::protocol::permission::CONTROL,
                        None,
                        password.as_ref(),
                        || {},
                        yq_core::protocol::our_features(),
                    )
                    .await
                    .unwrap_or_else(|e| panic!("run {run}: the connect failed: {e}"));
                    // The peer's first frame, payload read to the end.
                    let frame =
                        tokio::time::timeout(Duration::from_secs(10), session.next_frame_stream())
                            .await
                            .expect("run: no first frame within 10 s")
                            .expect("run: the frame queue failed")
                            .expect("run: the frame queue ended");
                    let deadline = std::time::Instant::now() + Duration::from_secs(10);
                    tokio::time::timeout(Duration::from_secs(10), frame.read_payload(deadline))
                        .await
                        .expect("run: the first frame's payload did not arrive")
                        .expect("run: the first frame's payload failed");
                    samples.push(started.elapsed().as_secs_f64() * 1000.0);
                }

                let p50 = samples.percentile(50.0).expect("run: no samples");
                let p95 = samples.percentile(95.0).expect("run: no samples");
                // M5's absolute judgment (the design's numbers); the
                // in-process floor above is a different quantity.
                assert!(
                    p50 <= 500.0,
                    "first frame p50 {p50:.1} ms exceeds M5's 500 ms"
                );
                assert!(
                    p95 <= 1500.0,
                    "first frame p95 {p95:.1} ms exceeds M5's 1.5 s"
                );
            })
            .await
            .expect("the cross-network measurement did not finish within its bound");
        });
}
