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

pub(crate) mod click;
pub(crate) mod click_pad;
mod controlled;
mod controller;
mod display;

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use report::{BenchThresholds, check_click, check_first_frame, check_stream};
use yq_core::transport::NodeEndpoint;

pub use click::{ClickOpts, run_click};
pub use first_frame::{FirstFrameOpts, run_first_frame};
pub use stream::{Detail, Source, StreamOpts, run_stream};

/// The bitrate a source's run defaults to when the command line names no
/// `--bitrate-kbps`: the middle of the design's M8 band for the synthetic
/// source (4K60 desktop content 50-150 Mbit/s; the MFT reads it once as a
/// CBR padding budget only - plan C probe / Task 4 - so rich content is
/// not held to it), plan A's 8000 otherwise.
pub fn default_bitrate_kbps(source: Source) -> u32 {
    match source {
        Source::Synth => 80_000,
        Source::Scene | Source::Desktop => 8_000,
    }
}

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
    /// Measure how long a click takes from the controller's send to a frame
    /// that shows it: the controlled child shows a click pad and injects
    /// the clicks, the controller child sends them through its input
    /// stream. This one really moves the cursor and clicks — only ever run
    /// on an unlocked desktop with nobody at the machine.
    Click(ClickArgs),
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
    /// Encode bitrate; defaults per source ([`default_bitrate_kbps`]:
    /// 8000, or the M8 middle 80000 for the synthetic source).
    #[arg(long)]
    pub bitrate_kbps: Option<u32>,
    /// What the capture films: the animated scene window, the desktop, or
    /// the synthetic source (the 4K path; no window is filmed).
    #[arg(long, value_enum, default_value_t = Source::Scene)]
    pub source: Source,
    /// Entropy per frame of `--source synth` (ignored by the other
    /// sources): plain is cheap content, rich is the 4K measurement's.
    #[arg(long, value_enum, default_value_t = Detail::Rich)]
    pub detail: Detail,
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
        let detail = args.detail;
        Self {
            seconds: args.seconds,
            width,
            height,
            // Unnamed: the source's default (8000, or M8's middle 80000
            // for the synthetic 4K source).
            bitrate_kbps: args
                .bitrate_kbps
                .unwrap_or_else(|| default_bitrate_kbps(source)),
            source,
            detail,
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
pub struct ClickArgs {
    /// How many clicks to send.
    #[arg(long, default_value_t = 100)]
    pub clicks: u32,
    /// Report file; defaults to docs/bench/reports/click.json.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Check the report against the thresholds; exit 1 on a miss.
    #[arg(long)]
    pub check: bool,
}

impl From<ClickArgs> for ClickOpts {
    fn from(args: ClickArgs) -> Self {
        Self {
            clicks: args.clicks,
            out: args
                .out
                .unwrap_or_else(|| PathBuf::from("docs/bench/reports/click.json")),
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
    /// Encode bitrate; defaults per source ([`default_bitrate_kbps`]).
    #[arg(long)]
    pub bitrate_kbps: Option<u32>,
    #[arg(long, value_enum, default_value_t = Source::Scene)]
    pub source: Source,
    /// Entropy per frame of `--source synth` (ignored by the other
    /// sources).
    #[arg(long, value_enum, default_value_t = Detail::Rich)]
    pub detail: Detail,
    /// Hidden: how many sequential controller connections to accept (the
    /// first-frame scenario reuses one process for all its runs).
    #[arg(long, hide = true, default_value_t = 1)]
    pub runs: u32,
    /// Hidden: show the click pad window over the desktop (the click
    /// scenario). Clicks on it are injected with `SendInput` and the pad
    /// logs when each repaint finished.
    #[arg(long, hide = true)]
    pub click_pad: bool,
    /// Hidden: the click pad's screen rectangle, `x,y,w,h` in screen pixels.
    #[arg(long, hide = true)]
    pub click_rect: Option<String>,
    /// Hidden: where the click pad writes its landing timestamps (a JSON
    /// object, key `painted_ns`).
    #[arg(long, hide = true)]
    pub click_log: Option<PathBuf>,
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
    /// Hidden: send this many clicks during the measurement (the click
    /// scenario; asks for the control permission).
    #[arg(long, hide = true)]
    pub click: Option<u32>,
    /// Hidden: where the clicks land, `x,y` on the protocol's 0..65535 axes.
    #[arg(long, hide = true)]
    pub click_target: Option<String>,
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
                // The synthetic source is gated on the design's 4K exit
                // condition (35 ms median on a synthetic source, section 8
                // step 1) plus its p99/fps initial values - not on the
                // 1080p gate the other sources run against.
                let thresholds = if opts.source == Source::Synth {
                    BenchThresholds::synth_4k()
                } else {
                    BenchThresholds::default()
                };
                match check_stream(&report, &thresholds) {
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
        Command::Click(args) => {
            let opts = ClickOpts::from(args);
            let report = click::run_click(opts.clone())?;
            stream::print_table(&report);
            if opts.check {
                match check_click(&report, &BenchThresholds::default()) {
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
