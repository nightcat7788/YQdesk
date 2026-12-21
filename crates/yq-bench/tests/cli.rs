//! Command line parsing (Task 16b): the two user scenarios with their
//! documented defaults, and the two hidden child subcommands the parent
//! spawns.

use std::path::PathBuf;

use clap::{CommandFactory, Parser};
use yq_bench::{Cli, Command, Source, StreamOpts};

#[test]
fn stream_defaults_match_the_plan() {
    let cli = Cli::parse_from(["yq-bench", "stream"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.seconds, 20);
    assert_eq!(opts.width, 1920);
    assert_eq!(opts.height, 1080);
    assert_eq!(opts.bitrate_kbps, 8000);
    assert_eq!(opts.source, Source::Scene);
    assert!(!opts.check, "--check defaults to off");
    assert!(
        !opts.skip_quiet_window,
        "skip_quiet_window is never set from the CLI"
    );
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/stream-1920x1080-scene.json"),
    );
}

#[test]
fn stream_flags_override_the_defaults() {
    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--seconds",
        "5",
        "--width",
        "1280",
        "--height",
        "720",
        "--bitrate-kbps",
        "4000",
        "--source",
        "desktop",
        "--out",
        "somewhere/report.json",
        "--check",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.seconds, 5);
    assert_eq!(opts.width, 1280);
    assert_eq!(opts.height, 720);
    assert_eq!(opts.bitrate_kbps, 4000);
    assert_eq!(opts.source, Source::Desktop);
    assert!(opts.check);
    assert_eq!(opts.out, PathBuf::from("somewhere/report.json"));
}

#[test]
fn first_frame_defaults_match_the_plan() {
    let cli = Cli::parse_from(["yq-bench", "first-frame"]);
    let Command::FirstFrame(args) = cli.command else {
        panic!("the first-frame subcommand should parse into Command::FirstFrame");
    };
    let opts = yq_bench::FirstFrameOpts::from(args);
    assert_eq!(opts.runs, 10);
    assert!(!opts.check, "--check defaults to off");
    assert!(
        !opts.skip_quiet_window,
        "skip_quiet_window is never set from the CLI"
    );
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/first-frame.json")
    );
}

#[test]
fn hidden_child_roles_parse_but_are_not_listed() {
    let cli = Cli::parse_from([
        "yq-bench",
        "_controlled",
        "--ticket-file",
        "ticket.txt",
        "--seconds",
        "4",
        "--width",
        "1280",
        "--height",
        "720",
        "--bitrate-kbps",
        "4000",
        "--source",
        "scene",
    ]);
    let Command::Controlled(args) = cli.command else {
        panic!("the _controlled subcommand should parse into Command::Controlled");
    };
    assert_eq!(args.ticket_file, PathBuf::from("ticket.txt"));
    assert_eq!(args.seconds, 4);
    assert_eq!(args.width, 1280);
    assert_eq!(args.height, 720);
    assert_eq!(args.bitrate_kbps, Some(4000));
    assert_eq!(args.source, Source::Scene);
    assert_eq!(args.runs, 1, "runs defaults to a single connection");

    let cli = Cli::parse_from([
        "yq-bench",
        "_controller",
        "--ticket-file",
        "ticket.txt",
        "--seconds",
        "2",
        "--report",
        "report.json",
        "--no-window-exclusion",
    ]);
    let Command::Controller(args) = cli.command else {
        panic!("the _controller subcommand should parse into Command::Controller");
    };
    assert_eq!(args.ticket_file, PathBuf::from("ticket.txt"));
    assert_eq!(args.seconds, 2);
    assert_eq!(args.report, PathBuf::from("report.json"));
    assert!(args.no_window_exclusion);
}

#[test]
fn the_child_roles_are_hidden_from_the_help() {
    let mut cmd = Cli::command();
    let hidden: Vec<String> = cmd
        .get_subcommands_mut()
        .filter(|sub| sub.is_hide_set())
        .map(|sub| sub.get_name().to_string())
        .collect();
    assert!(
        hidden.contains(&"_controlled".to_string()),
        "_controlled must be hidden"
    );
    assert!(
        hidden.contains(&"_controller".to_string()),
        "_controller must be hidden"
    );
}

/// The synthetic source parses with its own knobs: rich detail by default,
/// the M8-derived bitrate default, and the source label in the default
/// report path (plan C Task 9).
#[test]
fn synth_source_parses_with_m8_defaults_and_the_synth_label() {
    let cli = Cli::parse_from([
        "yq-bench", "stream", "--source", "synth", "--width", "3840", "--height", "2160",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.source, Source::Synth);
    assert_eq!(
        opts.detail,
        yq_bench::Detail::Rich,
        "rich is the 4K measurement's content"
    );
    assert_eq!(
        opts.bitrate_kbps, 80_000,
        "the synth default sits in the middle of the design's M8 band"
    );
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/stream-3840x2160-synth.json"),
    );
}

/// The scene default keeps its 8000 kbps; `--detail` follows onto the opts
/// wherever the source points (it is only read by `--source synth`).
#[test]
fn the_scene_default_keeps_its_bitrate_and_detail_follows_the_flag() {
    let cli = Cli::parse_from(["yq-bench", "stream", "--detail", "plain"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.bitrate_kbps, 8000, "the scene default is unchanged");
    assert_eq!(opts.detail, yq_bench::Detail::Plain);
    assert_eq!(opts.source, Source::Scene);
}

/// The bitrate default is a function of the source (M8's middle for the
/// synthetic 4K source, the plan A default otherwise).
#[test]
fn the_bitrate_default_follows_the_source() {
    assert_eq!(yq_bench::default_bitrate_kbps(Source::Synth), 80_000);
    assert_eq!(yq_bench::default_bitrate_kbps(Source::Scene), 8_000);
    assert_eq!(yq_bench::default_bitrate_kbps(Source::Desktop), 8_000);
}

/// The labels the child command line and the report notes carry.
#[test]
fn source_and_detail_labels_round_through_the_cli() {
    assert_eq!(Source::Synth.as_label(), "synth");
    assert_eq!(yq_bench::Detail::Plain.as_label(), "plain");
    assert_eq!(yq_bench::Detail::Rich.as_label(), "rich");
    let cli = Cli::parse_from([
        "yq-bench",
        "_controlled",
        "--ticket-file",
        "t.txt",
        "--source",
        "synth",
        "--detail",
        "plain",
    ]);
    let Command::Controlled(args) = cli.command else {
        panic!("the _controlled subcommand should parse into Command::Controlled");
    };
    assert_eq!(args.source, Source::Synth);
    assert_eq!(args.detail, yq_bench::Detail::Plain);
}
