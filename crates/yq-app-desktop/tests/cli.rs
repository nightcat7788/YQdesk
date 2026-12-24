//! `Cli` 解析与选项转换：不实例化任何 Slint 组件，纯逻辑测试。

use clap::Parser;
use yq_app_desktop::controller::ConnectTarget;
use yq_app_desktop::{AppError, Cli, Command, ControlledOpts, ControllerOpts};

#[test]
fn no_subcommand_defaults_to_controlled_for_double_click_launch() {
    let cli = Cli::try_parse_from(["yq-app-desktop"])
        .expect("double-clicking yq-app-desktop.exe with no args must parse");
    assert!(cli.command.is_none());
    let Command::Controlled(args) = cli.command_or_default() else {
        panic!("expected default command to be controlled");
    };
    assert_eq!(args.relay, "default");
    assert_eq!(args.display, 0);
    assert_eq!(args.width, 1920);
    assert_eq!(args.height, 1080);
    assert_eq!(args.bitrate_kbps, 8000);
    assert_eq!(args.auto_accept, "off");
}

#[test]
fn controlled_defaults() {
    let cli = Cli::parse_from(["yq-app-desktop", "controlled"]);
    let Command::Controlled(args) = cli.command_or_default() else {
        panic!("expected the controlled subcommand");
    };
    assert_eq!(args.relay, "default");
    assert_eq!(args.display, 0);
    assert_eq!(args.width, 1920);
    assert_eq!(args.height, 1080);
    assert_eq!(args.bitrate_kbps, 8000);
    assert_eq!(args.auto_accept, "off");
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
    let opts = ControlledOpts::try_from(expect_controlled(cli)).unwrap();
    assert_eq!(opts.relay, yq_core::transport::RelayOpt::Disabled);
    assert_eq!(opts.display, 1);
    assert_eq!(opts.width, 1280);
    assert_eq!(opts.height, 720);
    assert_eq!(opts.bitrate_kbps, 4000);
}

#[test]
fn controller_takes_the_ticket_positionally_and_requires_exactly_one_source() {
    // 位置参数（今天的命令行用法）照常工作。
    let cli = Cli::parse_from(["yq-app-desktop", "controller", "TICKET some-base64"]);
    let cmd = cli.command_or_default();
    let Command::Controller(ref args) = cmd else {
        panic!("expected the controller subcommand");
    };
    assert_eq!(args.ticket.as_deref(), Some("TICKET some-base64"));
    assert!(!args.no_pin);
    assert!(!args.exit_after_first_frame);
    assert!(!args.ticket_stdin);
    let opts = ControllerOpts::try_from(expect_controller(cmd)).unwrap();
    // Task 10：目标从单一票据文本换成枚举；命令行仍只产票据目标。
    assert_eq!(
        opts.target,
        ConnectTarget::Ticket("TICKET some-base64".into())
    );
    assert!(!opts.in_process);

    // --ticket-stdin 时省略位置参数（转换层去读标准输入，这里不测读取本身，
    // 只测两头的校验）。都不给：转换层拒绝。
    let cli = Cli::try_parse_from(["yq-app-desktop", "controller"]).unwrap();
    let err = ControllerOpts::try_from(expect_controller(cli.command_or_default())).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("位置参数") && message.contains("--ticket-stdin"),
        "error must name both sources, got: {message}"
    );
    assert!(matches!(err, AppError::Startup(_)));

    // 都给：同样拒绝。
    let cli = Cli::try_parse_from(["yq-app-desktop", "controller", "TICKET x", "--ticket-stdin"])
        .unwrap();
    let err = ControllerOpts::try_from(expect_controller(cli.command_or_default())).unwrap_err();
    assert!(matches!(err, AppError::Startup(_)));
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
    let opts = ControllerOpts::try_from(expect_controller(cli.command_or_default())).unwrap();
    assert_eq!(opts.target, ConnectTarget::Ticket("TICKET x".into()));
    assert!(opts.no_pin);
    assert!(opts.exit_after_first_frame);
}

#[test]
fn unknown_relay_value_is_rejected_with_an_explanation() {
    let cli = Cli::parse_from(["yq-app-desktop", "controlled", "--relay", "bogus"]);
    let err = ControlledOpts::try_from(expect_controlled(cli)).unwrap_err();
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
    let opts = ControlledOpts::try_from(expect_controlled(cli)).unwrap();
    assert_eq!(opts.relay, yq_core::transport::RelayOpt::Default);
}

#[test]
fn the_prompt_is_on_by_default() {
    let args = expect_controlled(Cli::try_parse_from(["yq-app-desktop", "controlled"]).unwrap());
    let opts = yq_app_desktop::ControlledOpts::try_from(args).unwrap();
    assert_eq!(opts.auto_accept, yq_app_desktop::AutoAccept::Off);
}

#[test]
fn auto_accept_takes_view_or_control() {
    for (value, expected) in [
        ("view", yq_app_desktop::AutoAccept::View),
        ("control", yq_app_desktop::AutoAccept::Control),
    ] {
        let args = expect_controlled(
            Cli::try_parse_from(["yq-app-desktop", "controlled", "--auto-accept", value]).unwrap(),
        );
        assert_eq!(
            yq_app_desktop::ControlledOpts::try_from(args)
                .unwrap()
                .auto_accept,
            expected
        );
    }
}

#[test]
fn an_unknown_auto_accept_value_is_rejected_with_an_explanation() {
    let args = expect_controlled(
        Cli::try_parse_from(["yq-app-desktop", "controlled", "--auto-accept", "yes"]).unwrap(),
    );
    let err = yq_app_desktop::ControlledOpts::try_from(args)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("--auto-accept") && err.contains("off"),
        "{err}"
    );
}

#[test]
fn the_controller_asks_for_control_by_default_and_view_is_an_option() {
    let cli = Cli::parse_from(["yq-app-desktop", "controller", "TICKET some-base64"]);
    let opts = ControllerOpts::try_from(expect_controller(cli.command_or_default())).unwrap();
    assert_eq!(opts.permission, yq_core::protocol::permission::CONTROL);

    let cli = Cli::parse_from([
        "yq-app-desktop",
        "controller",
        "--permission",
        "view",
        "TICKET some-base64",
    ]);
    let opts = ControllerOpts::try_from(expect_controller(cli.command_or_default())).unwrap();
    assert_eq!(opts.permission, yq_core::protocol::permission::VIEW);

    let odd = Cli::try_parse_from(["yq-app-desktop", "controller", "--permission", "root", "T"]);
    assert!(odd.is_err(), "--permission must take view or control");
}

fn expect_controlled(cli: Cli) -> yq_app_desktop::ControlledArgs {
    let Command::Controlled(args) = cli.command_or_default() else {
        panic!("expected the controlled subcommand");
    };
    args
}

fn expect_controller(command: Command) -> yq_app_desktop::ControllerArgs {
    let Command::Controller(args) = command else {
        panic!("expected the controller subcommand");
    };
    args
}
