//! The `yq-bench` measurement tool: the JSON report with its pass/fail
//! thresholds, the quiet-machine wait, the display guard, the animated
//! scene window, the capture-exclusion helper, and the `stream` /
//! `first-frame` scenarios that run the real two-process loop (Task 16b).
//!
//! The command line only parses arguments; all logic lives here so
//! integration tests can call into it directly. The two hidden
//! `_controlled` / `_controller` subcommands are the child roles the
//! scenarios spawn (the same executable talks to itself over loopback).

pub mod capture_exclude;
pub mod first_frame;
pub mod quiet_window;
pub mod report;
pub mod scene;
pub mod stream;

mod controlled;
mod controller;
mod display;

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use report::{BenchThresholds, check_first_frame, check_stream};
use yq_core::transport::NodeEndpoint;

pub use first_frame::{FirstFrameOpts, run_first_frame};
pub use stream::{Source, StreamOpts, run_stream};

/// The bench command line. `main.rs` only `Cli::parse()`s and hands the
/// command over to [`run_command`].
#[derive(Debug, Parser)]
#[command(name = "yq-bench", version, about = "YQdesk streaming benchmarks")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// One bench invocation. The two `_`-prefixed roles are internal: they are
/// spawned by `stream` / `first-frame` and hidden from the help.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Stream the scene window (or the desktop) to a local controller
    /// process and measure the full capture-to-render pipeline.
    Stream(StreamArgs),
    /// Measure the first-frame latency over `runs` fresh connections.
    FirstFrame(FirstFrameArgs),
    /// The controlled-side child role (spawned by the scenarios).
    #[command(name = "_controlled", hide = true)]
    Controlled(ControlledArgs),
    /// The controller-side child role (spawned by the scenarios).
    #[command(name = "_controller", hide = true)]
    Controller(ControllerArgs),
}

#[derive(Debug, Args)]
pub struct StreamArgs {
    /// Seconds to stream.
    #[arg(long, default_value_t = 20)]
    pub seconds: u64,
    /// Encode resolution (the capture is scaled onto it).
    #[arg(long, default_value_t = 1920)]
    pub width: u16,
    #[arg(long, default_value_t = 1080)]
    pub height: u16,
    #[arg(long, default_value_t = 8000)]
    pub bitrate_kbps: u32,
    /// What the capture films: the animated scene window or the desktop.
    #[arg(long, value_enum, default_value_t = Source::Scene)]
    pub source: Source,
    /// Report file; defaults to docs/bench/reports/stream-<w>x<h>-<source>.json.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Check the report against the thresholds; exit 1 on a miss.
    #[arg(long)]
    pub check: bool,
}

impl From<StreamArgs> for StreamOpts {
    fn from(args: StreamArgs) -> Self {
        let width = args.width;
        let height = args.height;
        let source = args.source;
        Self {
            seconds: args.seconds,
            width,
            height,
            bitrate_kbps: args.bitrate_kbps,
            source,
            out: args.out.unwrap_or_else(|| {
                PathBuf::from(format!(
                    "docs/bench/reports/stream-{width}x{height}-{}.json",
                    source.as_label(),
                ))
            }),
            check: args.check,
            // 命令行恒为假：等安静窗口是正式测量的行为，只有测试会跳过它。
            skip_quiet_window: false,
        }
    }
}

#[derive(Debug, Args)]
pub struct FirstFrameArgs {
    /// How many fresh connections to measure.
    #[arg(long, default_value_t = 10)]
    pub runs: u32,
    /// Report file; defaults to docs/bench/reports/first-frame.json.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Check the report against the thresholds; exit 1 on a miss.
    #[arg(long)]
    pub check: bool,
}

impl From<FirstFrameArgs> for FirstFrameOpts {
    fn from(args: FirstFrameArgs) -> Self {
        Self {
            runs: args.runs,
            out: args
                .out
                .unwrap_or_else(|| PathBuf::from("docs/bench/reports/first-frame.json")),
            check: args.check,
            // 同 StreamOpts：命令行恒为假。
            skip_quiet_window: false,
        }
    }
}

#[derive(Debug, Args)]
pub struct ControlledArgs {
    /// Where the connection ticket is published (written via a .tmp file
    /// first, then renamed into place).
    #[arg(long)]
    pub ticket_file: PathBuf,
    /// Seconds to stream once a controller connected.
    #[arg(long, default_value_t = 20)]
    pub seconds: u64,
    #[arg(long, default_value_t = 1920)]
    pub width: u16,
    #[arg(long, default_value_t = 1080)]
    pub height: u16,
    #[arg(long, default_value_t = 8000)]
    pub bitrate_kbps: u32,
    #[arg(long, value_enum, default_value_t = Source::Scene)]
    pub source: Source,
    /// Hidden: how many sequential controller connections to accept (the
    /// first-frame scenario reuses one process for all its runs).
    #[arg(long, hide = true, default_value_t = 1)]
    pub runs: u32,
}

#[derive(Debug, Args)]
pub struct ControllerArgs {
    #[arg(long)]
    pub ticket_file: PathBuf,
    /// Seconds to receive before stopping and writing the report.
    #[arg(long, default_value_t = 20)]
    pub seconds: u64,
    /// Where the measurement report is written (an intermediate file: the
    /// parent picks the scenario's stages from it and writes the final one).
    #[arg(long)]
    pub report: PathBuf,
    /// Leave the controller window as it is — captureable and not cloaked
    /// (default: exclude it from the capture and cloak it, so that its own
    /// presents cannot feed the capture on a same-machine run).
    #[arg(long)]
    pub no_window_exclusion: bool,
}

/// Hands one parsed command over to the library and returns the process
/// exit code: 0 on success, 1 when `--check` finds a missed threshold
/// (each miss printed). Errors come back as `Err` and main exits non-zero.
pub fn run_command(command: Command) -> Result<i32, String> {
    match command {
        Command::Stream(args) => {
            let opts = StreamOpts::from(args);
            let report = stream::run_stream(opts.clone())?;
            stream::print_table(&report);
            if opts.check {
                match check_stream(&report, &BenchThresholds::default()) {
                    Ok(()) => Ok(0),
                    Err(misses) => {
                        for miss in misses {
                            println!("{miss}");
                        }
                        Ok(1)
                    }
                }
            } else {
                Ok(0)
            }
        }
        Command::FirstFrame(args) => {
            let opts = FirstFrameOpts::from(args);
            let report = first_frame::run_first_frame(opts.clone())?;
            stream::print_table(&report);
            if opts.check {
                match check_first_frame(&report, &BenchThresholds::default()) {
                    Ok(()) => Ok(0),
                    Err(misses) => {
                        for miss in misses {
                            println!("{miss}");
                        }
                        Ok(1)
                    }
                }
            } else {
                Ok(0)
            }
        }
        Command::Controlled(args) => controlled::run(args).map(|()| 0),
        Command::Controller(args) => controller::run(args).map(|()| 0),
    }
}

/// Installs the stderr-only `tracing_subscriber` the child roles log
/// through (level from `RUST_LOG`, default `info`). The parent's stdout
/// carries only the report table, so every log line goes to stderr.
pub(crate) fn install_child_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .try_init();
}

/// The bound on the bounded endpoint close the child roles perform at
/// teardown.
pub(crate) const ENDPOINT_CLOSE_BOUND: Duration = Duration::from_secs(3);

/// Closes the endpoint under [`ENDPOINT_CLOSE_BOUND`] (review A-M3; the
/// same teardown discipline as `yq-app-desktop`): iroh's `Endpoint::close`
/// is async, and an unbounded wait has no place in teardown. A timeout is
/// only logged — the process exits right after, and the drop that follows
/// is the same last-handle close the app falls back to.
pub(crate) async fn close_endpoint(node: &NodeEndpoint) {
    if tokio::time::timeout(ENDPOINT_CLOSE_BOUND, node.endpoint.close())
        .await
        .is_err()
    {
        tracing::warn!(
            "the endpoint did not close within {} s; dropping it",
            ENDPOINT_CLOSE_BOUND.as_secs()
        );
    }
}

/// Current Unix time in milliseconds (`measured_at_system_ms` note).
pub(crate) fn unix_ms_now() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}
