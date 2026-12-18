//! `Cli` 解析与选项转换：不实例化任何 Slint 组件，纯逻辑测试。

use clap::Parser;
use yq_app_desktop::{AppError, Cli, Command, ControlledOpts};

#[test]
fn controlled_defaults() {
    let cli = Cli::parse_from(["yq-app-desktop", "controlled"]);
    let Command::Controlled(args) = cli.command else {
        panic!("expected the controlled subcommand");
    };
    assert_eq!(args.relay, "default");
    assert_eq!(args.display, 0);
    assert_eq!(args.width, 1920);
    assert_eq!(args.height, 1080);
    assert_eq!(args.bitrate_kbps, 8000);
}

#[test]
fn controlled_accepts_explicit_values() {
    let cli = Cli::parse_from([
        "yq-app-desktop",
        "controlled",
        "--relay",
        "disabled",
        "--display",
        "1",
        "--width",
        "1280",
        "--height",
        "720",
        "--bitrate-kbps",
        "4000",
    ]);
    let opts = ControlledOpts::try_from(expect_controlled(cli.command)).unwrap();
    assert_eq!(opts.relay, yq_core::transport::RelayOpt::Disabled);
    assert_eq!(opts.display, 1);
    assert_eq!(opts.width, 1280);
    assert_eq!(opts.height, 720);
    assert_eq!(opts.bitrate_kbps, 4000);
}

#[test]
fn controller_requires_a_ticket() {
    let missing = Cli::try_parse_from(["yq-app-desktop", "controller"]);
    assert!(
        missing.is_err(),
        "controller without a ticket must fail to parse"
    );

    let cli = Cli::parse_from(["yq-app-desktop", "controller", "TICKET some-base64"]);
    let Command::Controller(args) = cli.command else {
        panic!("expected the controller subcommand");
    };
    assert_eq!(args.ticket, "TICKET some-base64");
    assert!(!args.no_pin);
    assert!(!args.exit_after_first_frame);
}

#[test]
fn controller_flags_set_to_true_and_convert() {
    let cli = Cli::parse_from([
        "yq-app-desktop",
        "controller",
        "TICKET x",
        "--no-pin",
        "--exit-after-first-frame",
    ]);
    let Command::Controller(args) = cli.command else {
        panic!("expected the controller subcommand");
    };
    let opts = yq_app_desktop::ControllerOpts::from(args);
    assert_eq!(opts.ticket, "TICKET x");
    assert!(opts.no_pin);
    assert!(opts.exit_after_first_frame);
}

#[test]
fn unknown_relay_value_is_rejected_with_an_explanation() {
    let cli = Cli::parse_from(["yq-app-desktop", "controlled", "--relay", "bogus"]);
    let err = ControlledOpts::try_from(expect_controlled(cli.command)).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("disabled") && message.contains("default"),
        "error must name the valid values, got: {message}"
    );
    assert!(matches!(err, AppError::Startup(_)));
}

#[test]
fn default_relay_converts_to_relay_opt_default() {
    let cli = Cli::parse_from(["yq-app-desktop", "controlled"]);
    let opts = ControlledOpts::try_from(expect_controlled(cli.command)).unwrap();
    assert_eq!(opts.relay, yq_core::transport::RelayOpt::Default);
}

fn expect_controlled(command: Command) -> yq_app_desktop::ControlledArgs {
    let Command::Controlled(args) = command else {
        panic!("expected the controlled subcommand");
    };
    args
}
