//! The `file` scenario's command line and the M3 gate (Task 12). The tests
//! parse the command line and judge synthetic reports only: nothing of the
//! bench is run as a measurement here — no child processes, no window, no
//! desktop capture. The real loopback number is recorded as owed.

use std::path::PathBuf;

use clap::{CommandFactory, Parser};
use yq_bench::file::check_file;
use yq_bench::report::Report;
use yq_bench::{Cli, Command};
use yq_core::stats::StageStat;

/// One `throughput_mbps` stage with everything filled around `p50`.
fn throughput_stage(p50: f64) -> StageStat {
    StageStat {
        name: "throughput_mbps".into(),
        unit: "Mbps".into(),
        count: 10,
        p50: Some(p50),
        p95: Some(p50 + 5.0),
        p99: Some(p50 + 8.0),
        mean: Some(p50),
        max: Some(p50 + 10.0),
    }
}

/// A synthetic capped-run report: `bytes` received over a `cap_mbps` link.
/// `size_mb` is what the scenario transfers (a complete transfer moves
/// exactly `size_mb` MiB).
fn report_with(size_mb: u64, bytes: u64, p50: f64) -> Report {
    Report {
        title: "file 256 MiB in-process capped 100 Mbps (synthetic)".into(),
        env: serde_json::json!({}),
        network_label: "in-process-capped".into(),
        stages: vec![throughput_stage(p50)],
        notes: vec!["scenario: synthetic report for the gate test".into()],
        extra: Some(serde_json::json!({
            "bytes": bytes,
            "seconds": 10,
            "cap_mbps": 100,
            "size_mb": size_mb,
        })),
    }
}

#[test]
fn file_defaults_match_the_plan() {
    // file 子命令解析：seconds 10、size_mb 256、无 cap、check 关、
    // out = docs/bench/reports/file-loopback.json。
    let cli = Cli::parse_from(["yq-bench", "file"]);
    let Command::File(args) = cli.command else {
        panic!("the file subcommand should parse into Command::File");
    };
    let opts = yq_bench::FileOpts::from(args);
    assert_eq!(opts.seconds, 10);
    assert_eq!(opts.size_mb, 256);
    assert_eq!(opts.cap_mbps, None);
    assert!(!opts.check);
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/file-loopback.json")
    );
    // 有限速值时默认名跟着走：file-capped-N.json。
    let cli = Cli::parse_from(["yq-bench", "file", "--cap-mbps", "100"]);
    let Command::File(args) = cli.command else {
        panic!("the file subcommand should parse into Command::File");
    };
    let opts = yq_bench::FileOpts::from(args);
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/file-capped-100.json")
    );
}

#[test]
fn file_cap_checks_need_a_cap() {
    // `file --check`（无 --cap-mbps）解析后 run_command 返回 Err——回环没有
    // "链路带宽"可除，门禁只认限速链路；错误在起任何子进程之前就返回。
    let cli = Cli::parse_from(["yq-bench", "file", "--check"]);
    let Command::File(args) = cli.command else {
        panic!("the file subcommand should parse into Command::File");
    };
    let error = yq_bench::run_command(Command::File(args)).unwrap_err();
    assert!(
        error.contains("--cap-mbps"),
        "the error must name the missing cap: {error}"
    );
}

#[test]
fn hidden_file_child_roles_parse_but_are_not_listed() {
    // 两个隐藏角色各一条：带着 FileChildArgs 的四个参数能解析成各自的角色，
    // 且名字不出现在 help 的长列表里（与 `_controlled` / `_controller` 同款）。
    let cli = Cli::parse_from([
        "yq-bench",
        "_file_controlled",
        "--ticket-file",
        "ticket.txt",
        "--seconds",
        "5",
        "--size-mb",
        "16",
        "--report",
        "controlled.json",
    ]);
    let Command::FileControlled(args) = cli.command else {
        panic!("the _file_controlled subcommand should parse into Command::FileControlled");
    };
    assert_eq!(args.seconds, 5);
    assert_eq!(args.size_mb, 16);
    assert_eq!(args.report, Some(PathBuf::from("controlled.json")));

    let controlled = Cli::try_parse_from([
        "yq-bench",
        "_file_controlled",
        "--ticket-file",
        "ticket.txt",
    ])
    .expect("the parent starts the controlled child without a report path");
    assert!(matches!(controlled.command, Command::FileControlled(args) if args.report.is_none()));

    let cli = Cli::parse_from([
        "yq-bench",
        "_file_controller",
        "--ticket-file",
        "ticket.txt",
        "--seconds",
        "5",
        "--size-mb",
        "16",
        "--report",
        "controller.json",
    ]);
    let Command::FileController(args) = cli.command else {
        panic!("the _file_controller subcommand should parse into Command::FileController");
    };
    assert_eq!(args.report, Some(PathBuf::from("controller.json")));

    let help = Cli::command().render_help().to_string();
    assert!(
        !help.contains("_file_controlled"),
        "the hidden child role must not appear in the help"
    );
    assert!(
        !help.contains("_file_controller"),
        "the hidden child role must not appear in the help"
    );
}

#[test]
fn the_m3_gate_passes_and_fails_on_synthetic_reports() {
    // 合成 Report（stages 一个 throughput_mbps，p50 95 / 85，cap 100）：
    // check_file(95) == Ok；check_file(85) 回 Err 且 miss 里写明 90 的线；
    // bytes 不足的合成报告也回 Err（传输没完成就没有门槛可判）。
    let complete = 256 * 1024 * 1024;
    assert!(
        check_file(&report_with(256, complete, 95.0), 100).is_ok(),
        "95 Mbps against a 100 Mbps cap passes the 90% gate"
    );
    let misses = check_file(&report_with(256, complete, 85.0), 100).unwrap_err();
    assert!(
        misses.iter().any(|miss| miss.contains("90")),
        "the miss must name the 90 Mbps line (0.9 x cap): {misses:?}"
    );
    // 没传完（bytes 远小于 size_mb）：没有门槛可判。
    let misses = check_file(&report_with(256, 1024, 95.0), 100).unwrap_err();
    assert!(
        misses.iter().any(|miss| miss.contains("bytes")),
        "the incomplete-transfer miss must say so: {misses:?}"
    );
    // 门槛要的 stage 缺了：同样过不了。
    let mut report = report_with(256, complete, 95.0);
    report.stages.clear();
    assert!(check_file(&report, 100).is_err());
}
