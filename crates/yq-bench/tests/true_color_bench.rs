use clap::Parser;
use yq_bench::true_color::{
    BUDGET_120HZ_MS, BUDGET_144HZ_MS, TrueColorOpts, check_true_color, run_true_color,
};
use yq_bench::{Cli, Command, run_command};

#[test]
fn true_color_cli_parses_defaults_and_flags() {
    let cli = Cli::parse_from(["yq-bench", "true-color"]);
    let Command::TrueColor(args) = cli.command else {
        panic!("expected Command::TrueColor");
    };
    let opts = TrueColorOpts::from(args);
    assert_eq!(opts.frames, 144);
    assert!(opts.out.is_none());
    assert!(!opts.check);
}

#[test]
fn true_color_bench_verifies_lossless_text_vs_420_and_high_fps_pacer() {
    let report = run_true_color(TrueColorOpts {
        frames: 60,
        out: None,
        check: true,
    })
    .expect("true_color benchmark succeeds");

    assert_eq!(report.fidelity.yuv444_max_abs_error, 0);
    assert_eq!(report.fidelity.yuv444_psnr, "inf");
    assert!(report.fidelity.yuv444_is_lossless);
    assert!(
        report.fidelity.nv12_text_edge_max_abs_error >= 64,
        "4:2:0 subsampling must exhibit significant error on 1px colored IDE text edges, got {}",
        report.fidelity.nv12_text_edge_max_abs_error
    );

    assert!((1199..=1201).contains(&report.loop_120hz.pacer_10s_source240_releases));
    assert!((1439..=1441).contains(&report.loop_144hz.pacer_10s_source240_releases));
    assert!(report.loop_120hz.p50_ms <= BUDGET_120HZ_MS);
    assert!(report.loop_144hz.p50_ms <= BUDGET_144HZ_MS);

    check_true_color(&report).expect("all true-color thresholds pass");
}

#[test]
fn true_color_command_exits_zero_with_check() {
    let cli = Cli::parse_from(["yq-bench", "true-color", "--frames", "40", "--check"]);
    let exit_code = run_command(cli.command).expect("run_command succeeds");
    assert_eq!(exit_code, 0);
}
