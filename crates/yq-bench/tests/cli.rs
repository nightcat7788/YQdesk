//! Command line parsing (Task 16b): the two user scenarios with their
//! documented defaults, and the two hidden child subcommands the parent
//! spawns.

use std::path::PathBuf;

use clap::{CommandFactory, Parser};
use yq_bench::{Cli, Command, Source, StreamOpts};
use yq_core::media::fec::{FecMode, FecRatio};
use yq_core::media::send::AdaptMode;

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

/// `stream --no-window-exclusion` parses with the flag on, and a plain
/// `stream` run leaves it off: the flag exists only for looking at the
/// picture (plan C Task 13's manual acceptance), the default keeps the
/// window excluded from the capture and cloaked as every measurement
/// needs.
#[test]
fn stream_parses_the_no_window_exclusion_flag() {
    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--no-window-exclusion",
        "--seconds",
        "5",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert!(
        args.no_window_exclusion,
        "--no-window-exclusion must parse into the stream args"
    );
    let opts = StreamOpts::from(args);
    assert!(
        opts.no_window_exclusion,
        "the flag must carry into the stream opts"
    );

    let cli = Cli::parse_from(["yq-bench", "stream", "--seconds", "5"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert!(
        !args.no_window_exclusion,
        "without the flag the run stays a measurement: the window stays excluded"
    );
}

/// The fps cap reaches the controlled side (`stream --fps-cap` passes the
/// value to the `_controlled` child): the child parses it, and its own
/// default stays uncapped.
#[test]
fn the_controlled_side_parses_the_fps_cap() {
    let cli = Cli::parse_from([
        "yq-bench",
        "_controlled",
        "--ticket-file",
        "t.txt",
        "--fps-cap",
        "30",
    ]);
    let Command::Controlled(args) = cli.command else {
        panic!("the _controlled subcommand should parse into Command::Controlled");
    };
    assert_eq!(args.fps_cap, 30, "the parent's cap carries onto the child");

    let cli = Cli::parse_from(["yq-bench", "_controlled", "--ticket-file", "t.txt"]);
    let Command::Controlled(args) = cli.command else {
        panic!("the _controlled subcommand should parse into Command::Controlled");
    };
    assert_eq!(
        args.fps_cap, 0,
        "the controlled side is uncapped by default"
    );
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

/// The weak-net flags parse with their documented defaults (plan C Task 8):
/// the clean two-process path is untouched by default.
#[test]
fn weaknet_flags_parse_with_their_defaults() {
    let cli = Cli::parse_from(["yq-bench", "stream"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.impaired, yq_bench::ImpairedProfile::None);
    assert_eq!(opts.cc, yq_bench::Cc::Cubic);
    assert_eq!(opts.fps_cap, 0, "no fps cap by default");
    assert_eq!(
        opts.adapt,
        AdaptMode::Off,
        "the controller is off by default"
    );
    assert_eq!(opts.fec, FecMode::Off, "fec defaults to off");
    assert!(!opts.intra_refresh, "intra-refresh defaults to off");
    assert_eq!(opts.rc, yq_bench::RateMode::Cbr);
    assert_eq!(opts.seed, 7, "the link's default seed");
    assert_eq!(opts.bitrate_kbps, 8000, "the clean default is unchanged");
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/stream-1920x1080-scene.json"),
        "the clean default keeps its path"
    );
}

/// The impaired flags carry onto the opts, the bitrate default collapses to
/// the link's 8000, and the report file name gains the link label.
#[test]
fn the_impaired_flags_carry_onto_the_opts_and_the_file_name() {
    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--impaired",
        "loss2",
        "--cc",
        "bbr3",
        "--fps-cap",
        "30",
        "--adapt",
        "--rc",
        "uvbr",
        "--seed",
        "9",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    assert_eq!(opts.impaired, yq_bench::ImpairedProfile::Loss2);
    assert_eq!(opts.cc, yq_bench::Cc::Bbr3);
    assert_eq!(opts.fps_cap, 30);
    assert_eq!(opts.adapt, AdaptMode::V1);
    assert_eq!(opts.rc, yq_bench::RateMode::Uvbr);
    assert_eq!(opts.seed, 9);
    assert_eq!(
        opts.bitrate_kbps, 8000,
        "the impaired default is 8000 whatever the source"
    );
    assert_eq!(
        opts.out,
        PathBuf::from("docs/bench/reports/stream-1920x1080-scene-loss2-adapt-bbr3.json"),
        "the file name carries the link, the adapt switch and the controller"
    );
}

/// The synthetic source's 80000 default stands only on the clean path: on
/// an impaired link it would be 20x the 4 Mbit/s cap.
#[test]
fn the_impaired_bitrate_default_ignores_the_source() {
    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--source",
        "synth",
        "--impaired",
        "cap4",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert_eq!(StreamOpts::from(args).bitrate_kbps, 8000);

    let cli = Cli::parse_from(["yq-bench", "stream", "--source", "synth"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert_eq!(StreamOpts::from(args).bitrate_kbps, 80_000);
}

/// `--cc` without `--impaired` is rejected with the reason; the impaired
/// combinations and the clean default are accepted.
#[test]
fn cc_without_impaired_is_rejected() {
    let cli = Cli::parse_from(["yq-bench", "stream", "--cc", "bbr3"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    let err = yq_bench::validate_stream(&opts).unwrap_err();
    assert!(
        err.contains("--cc bbr3 needs --impaired"),
        "the rejection names the flag and the reason: {err}"
    );

    let cli = Cli::parse_from(["yq-bench", "stream", "--impaired", "m4", "--cc", "bbr3"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert!(yq_bench::validate_stream(&StreamOpts::from(args)).is_ok());

    let cli = Cli::parse_from(["yq-bench", "stream"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert!(yq_bench::validate_stream(&StreamOpts::from(args)).is_ok());
}

/// The cap4 gate needs a run long enough to hold a steady window after its
/// settle window: a 10-second `--check` run is rejected with the reason,
/// a 20-second one is accepted.
#[test]
fn the_cap4_gate_needs_at_least_twenty_seconds() {
    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--source",
        "synth",
        "--impaired",
        "cap4",
        "--adapt",
        "--seconds",
        "10",
        "--check",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let err = yq_bench::validate_stream(&StreamOpts::from(args)).unwrap_err();
    assert!(
        err.contains("needs --seconds >= 20"),
        "the rejection says why: {err}"
    );

    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--source",
        "synth",
        "--impaired",
        "cap4",
        "--adapt",
        "--seconds",
        "30",
        "--check",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert!(yq_bench::validate_stream(&StreamOpts::from(args)).is_ok());
}

/// `--no-window-exclusion` with `--impaired` is rejected with the reason;
/// the clean two-process combination is accepted.
#[test]
fn no_window_exclusion_with_impaired_is_rejected() {
    let cli = Cli::parse_from([
        "yq-bench",
        "stream",
        "--impaired",
        "loss2",
        "--no-window-exclusion",
    ]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    let opts = StreamOpts::from(args);
    let err = yq_bench::validate_stream(&opts).unwrap_err();
    assert!(
        err.contains("--no-window-exclusion") && err.contains("--impaired"),
        "the rejection names both flags and the reason: {err}"
    );

    let cli = Cli::parse_from(["yq-bench", "stream", "--no-window-exclusion"]);
    let Command::Stream(args) = cli.command else {
        panic!("the stream subcommand should parse into Command::Stream");
    };
    assert!(yq_bench::validate_stream(&StreamOpts::from(args)).is_ok());
}

#[test]
fn adapt_bare_flag_means_v1_and_the_value_selects_the_mode() {
    let parse = |extra: &[&str]| {
        let mut argv = vec!["yq-bench", "stream"];
        argv.extend_from_slice(extra);
        let Command::Stream(args) = Cli::parse_from(argv).command else {
            panic!("expected stream command");
        };
        StreamOpts::from(args).adapt
    };
    assert_eq!(parse(&[]), AdaptMode::Off);
    assert_eq!(parse(&["--adapt"]), AdaptMode::V1);
    assert_eq!(parse(&["--adapt", "v1"]), AdaptMode::V1);
    assert_eq!(parse(&["--adapt", "v2"]), AdaptMode::V2);
    assert_eq!(parse(&["--adapt", "off"]), AdaptMode::Off);
}

#[test]
fn fec_flag_parses_off_auto_and_ratios() {
    for (raw, expected) in [
        ("off", FecMode::Off),
        ("auto", FecMode::Auto),
        ("0", FecMode::Fixed(FecRatio(0))),
        ("1/32", FecMode::Fixed(FecRatio(1))),
        ("1/16", FecMode::Fixed(FecRatio(2))),
        ("1/8", FecMode::Fixed(FecRatio(4))),
        ("1/4", FecMode::Fixed(FecRatio(8))),
    ] {
        let Command::Stream(args) = Cli::parse_from(["yq-bench", "stream", "--fec", raw]).command
        else {
            panic!("expected stream command");
        };
        assert_eq!(StreamOpts::from(args).fec, expected, "--fec {raw}");
    }
}

#[test]
fn fec_flag_rejects_other_strings() {
    let err = Cli::try_parse_from(["yq-bench", "stream", "--fec", "1/3"])
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("off") && err.contains("auto") && err.contains("1/8"),
        "expected legal values in error: {err}"
    );
}

#[test]
fn cc_accepts_delay() {
    let Command::Stream(args) =
        Cli::parse_from(["yq-bench", "stream", "--impaired", "loss2", "--cc", "delay"]).command
    else {
        panic!("expected stream command");
    };
    assert_eq!(StreamOpts::from(args).cc, yq_bench::Cc::Delay);
}

#[test]
fn intra_refresh_defaults_to_off() {
    let Command::Stream(args) = Cli::parse_from(["yq-bench", "stream"]).command else {
        panic!("expected stream command");
    };
    assert!(!StreamOpts::from(args).intra_refresh);

    let Command::Stream(args) = Cli::parse_from(["yq-bench", "stream", "--intra-refresh"]).command
    else {
        panic!("expected stream command");
    };
    assert!(StreamOpts::from(args).intra_refresh);
}

#[test]
fn the_default_report_name_names_the_mechanisms() {
    let Command::Stream(args) = Cli::parse_from([
        "yq-bench",
        "stream",
        "--impaired",
        "loss2",
        "--adapt",
        "v2",
        "--fec",
        "1/8",
        "--cc",
        "delay",
        "--intra-refresh",
    ])
    .command
    else {
        panic!("expected stream command");
    };
    assert_eq!(
        StreamOpts::from(args).out,
        PathBuf::from("docs/bench/reports/stream-1920x1080-scene-loss2-v2-fec-1-8-delay-ir.json")
    );
}
