//! The `yq-bench` measurement tool: the JSON report with its pass/fail
//! thresholds, the quiet-machine wait, the display guard, the animated
//! scene window, the capture-exclusion helper, and the `stream` /
//! `first-frame` scenarios that run the real two-process loop (Task 16b),
//! plus the `file` scenario and its M3 gate (Task 12).
//!
//! The command line only parses arguments; all logic lives here so
//! integration tests can call into it directly. The two hidden
//! `_controlled` / `_controller` subcommands are the child roles the
//! scenarios spawn (the same executable talks to itself over loopback).

pub mod audio;
pub mod capture_exclude;
pub mod directory;
pub mod file;
pub mod first_frame;
pub mod quiet_window;
pub mod report;
pub mod scene;
pub mod stream;
pub mod true_color;
pub mod weaknet;

pub(crate) mod click;
pub(crate) mod click_pad;
mod controlled;
mod controller;
mod display;

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use report::{BenchThresholds, check_click, check_first_frame, check_stream};
use yq_core::media::fec::{FecMode, FecRatio};
use yq_core::media::send::AdaptMode;
use yq_core::transport::NodeEndpoint;

pub use audio::{AudioOpts, check_audio, run_audio};
pub use click::{ClickOpts, run_click};
pub use directory::DirectoryOpts;
pub use file::{FileOpts, check_file, run_file};
pub use first_frame::{FirstFrameOpts, run_first_frame};
pub use stream::{Detail, Source, StreamOpts, run_stream};
pub use true_color::{TrueColorOpts, TrueColorReport, check_true_color, run_true_color};
pub use weaknet::{Cc, ImpairedProfile, RateMode, proposed_gate_notes};

/// Parses `--adapt off|v1|v2` (bare `--adapt` maps to `v1` via clap).
pub fn parse_adapt_mode(s: &str) -> Result<AdaptMode, String> {
    match s {
        "off" => Ok(AdaptMode::Off),
        "v1" => Ok(AdaptMode::V1),
        "v2" => Ok(AdaptMode::V2),
        other => Err(format!(
            "invalid --adapt value {other:?}; expected one of: off, v1, v2"
        )),
    }
}

/// Parses `--fec off|auto|0|1/32|1/16|1/8|1/4` into `yq_core`'s `FecMode`.
pub fn parse_fec_mode(s: &str) -> Result<FecMode, String> {
    match s {
        "off" => Ok(FecMode::Off),
        "auto" => Ok(FecMode::Auto),
        "0" => Ok(FecMode::Fixed(FecRatio(0))),
        "1/32" => Ok(FecMode::Fixed(FecRatio(1))),
        "1/16" => Ok(FecMode::Fixed(FecRatio(2))),
        "1/8" => Ok(FecMode::Fixed(FecRatio(4))),
        "1/4" => Ok(FecMode::Fixed(FecRatio(8))),
        other => Err(format!(
            "invalid --fec value {other:?}; expected one of: off, auto, 0, 1/32, 1/16, 1/8, 1/4"
        )),
    }
}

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

/// The bitrate default of an impaired run: the impaired links sit at or
/// under 4 Mbit/s, so the source's own default (the synthetic 4K source's
/// 80000) would be 20x the cap - the construction bitrate of an impaired
/// run is 8000 whatever the source films.
pub(crate) fn default_bitrate_for(opts_impaired: ImpairedProfile, source: Source) -> u32 {
    match opts_impaired {
        ImpairedProfile::None => default_bitrate_kbps(source),
        _ => 8_000,
    }
}

/// The cross-flag rules the parser cannot express.
///
/// `--cc` without `--impaired` is rejected: on the clean two-process path
/// the congestion controller has nothing measurable to do (the probe's
/// clean-loopback bulk numbers differ by under 0.1 s and no latency stage
/// moves), while the plumbing - new flags on the two hidden child roles and
/// both child builders - would spread across the files plan B's Task 16 is
/// editing, for a knob whose effect lives on the impaired path. There the
/// scenario runs in-process and takes `--cc` directly.
///
/// `--no-window-exclusion` with `--impaired` is rejected too: the impaired
/// scenarios run in-process and present into a fake presenter, so there is
/// no controller window to leave visible — the flag would be silently inert
/// on a path whose help text promises its report fails `--check`.
pub fn validate_stream(opts: &StreamOpts) -> Result<(), String> {
    if opts.impaired == ImpairedProfile::None && opts.cc != Cc::Cubic {
        return Err(format!(
            "--cc {} needs --impaired: on the clean two-process path the \
             congestion controller has nothing measurable to do; the impaired \
             scenarios run in-process and take --cc directly",
            opts.cc.as_label()
        ));
    }
    // The flag's help promises that a look run's report fails `--check`; on
    // the impaired path that promise could not be kept (the run is
    // dispatched to the weak-net scenario, which has no window and reads no
    // notes), so the flag would be silently inert there.
    if opts.impaired != ImpairedProfile::None && opts.no_window_exclusion {
        return Err(
            "--no-window-exclusion has nothing to skip on an --impaired run: \
             the impaired scenarios run in-process and present into a fake \
             presenter, with no controller window to leave visible"
                .to_string(),
        );
    }
    // The cap4 gate judges the steady state after the 10 s settle window;
    // a run shorter than that window plus another window of it has nothing
    // the gate can judge.
    if opts.impaired == ImpairedProfile::Cap4
        && matches!(opts.adapt, AdaptMode::V1 | AdaptMode::V2)
        && opts.check
        && opts.seconds < 20
    {
        return Err(format!(
            "--impaired cap4 --adapt --check needs --seconds >= 20: the settle \
             window alone is 10 s, and at least 10 s of steady state after it \
             is what the gate judges (got {} s)",
            opts.seconds
        ));
    }
    Ok(())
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
    /// Measure the audio pipeline's M10 floor, entirely in process: the
    /// fake capture, the fake sink and a fake clock, real Opus, and a
    /// seeded loss/jitter shim standing in for the link. No window, no
    /// audio device, no session — nothing here touches the machine.
    Audio(AudioArgs),
    /// Measure the file transfer's throughput and judge the design's M3
    /// gate (at least 90% of the link's bandwidth). With `--cap-mbps N`
    /// the run is one process over the capped testutil link (gated);
    /// without it the two-process loopback scenario runs (recorded, never
    /// gated — loopback has no link bandwidth).
    File(FileArgs),
    /// The controlled-side child role of the file scenario (spawned by
    /// `file`).
    #[command(name = "_file_controlled", hide = true)]
    FileControlled(FileChildArgs),
    /// The controller-side child role of the file scenario (spawned by
    /// `file`).
    #[command(name = "_file_controller", hide = true)]
    FileController(FileChildArgs),
    /// The directory scenario (plan 2A Task 14): M5's first-frame rounds
    /// and M1's keep-rate rounds over the product path — a fresh in-process
    /// `yq-server` per round (HTTP + SQLite on loopback, relay off), the
    /// directory client, the impaired link, the fake presenter. No window,
    /// no desktop; the numbers are labelled `in-process-loopback`.
    Directory(DirectoryArgs),
    /// Stage 4A benchmark: 4:4:4 true-color lossless-text fidelity vs BT.709
    /// 4:2:0 and 120Hz/144Hz FramePacer + Yuv444 throughput.
    TrueColor(TrueColorArgs),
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
    /// The impaired link the run streams over. `none` (the default) runs
    /// today's two-process scenario unchanged; the others run the in-process
    /// weak-net scenario (the `weaknet` module): one process, the testutil
    /// link, the receiver presenting into a fake presenter — no window.
    #[arg(long, value_enum, default_value_t = ImpairedProfile::None)]
    pub impaired: ImpairedProfile,
    /// The congestion controller of an impaired run's endpoints
    /// (`--cc` needs `--impaired`).
    #[arg(long, value_enum, default_value_t = Cc::Cubic)]
    pub cc: Cc,
    /// Upper bound on the frames the capture hands over, fps; 0 (the
    /// default) is no cap.
    #[arg(long, default_value_t = 0)]
    pub fps_cap: u32,
    /// Adaptation mode: bare `--adapt` keeps v1; `--adapt off|v1|v2` selects explicitly.
    #[arg(
        long,
        num_args(0..=1),
        default_value = "off",
        default_missing_value = "v1",
        value_parser = parse_adapt_mode
    )]
    pub adapt: AdaptMode,
    /// Reed-Solomon FEC mode: `off`, `auto`, or fixed ratio `0|1/32|1/16|1/8|1/4`.
    #[arg(long, value_parser = parse_fec_mode, default_value = "off")]
    pub fec: FecMode,
    /// Enable the gradual intra-refresh lever during keyframe-storm recovery.
    #[arg(long, default_value_t = false)]
    pub intra_refresh: bool,
    /// The encoder's rate-control mode: cbr pads cheap frames up to the
    /// constructed budget, uvbr does not pad (Task 4's measurement).
    #[arg(long, value_enum, default_value_t = RateMode::Cbr)]
    pub rc: RateMode,
    /// The impaired link's seed (the same seed makes the same decisions).
    #[arg(long, default_value_t = 7)]
    pub seed: u64,
    /// Look only: leave the controller's window visible on the desktop
    /// instead of excluding it from the capture and cloaking it, so a
    /// person can watch the stream (plan C Task 13's manual acceptance:
    /// look at the 4K synthetic source and the 30 fps cap and say how it
    /// looks). Such a run is never a measurement — the visible window can
    /// feed the capture with its own frames — and its report fails
    /// `--check`.
    #[arg(long)]
    pub no_window_exclusion: bool,
    /// Report file; defaults to docs/bench/reports/stream-<w>x<h>-<source>
    /// [-<impaired>].json.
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
        let impaired = args.impaired;
        Self {
            seconds: args.seconds,
            width,
            height,
            // Unnamed: on an impaired link 8000 (the links sit at or under
            // 4 Mbit/s; the synthetic 4K source's 80000 would be 20x the
            // cap), else the source's default.
            bitrate_kbps: args
                .bitrate_kbps
                .unwrap_or_else(|| default_bitrate_for(impaired, source)),
            source,
            detail,
            impaired,
            cc: args.cc,
            fps_cap: args.fps_cap,
            adapt: args.adapt,
            fec: args.fec,
            intra_refresh: args.intra_refresh,
            rc: args.rc,
            seed: args.seed,
            no_window_exclusion: args.no_window_exclusion,
            out: args.out.unwrap_or_else(|| match impaired {
                ImpairedProfile::None => PathBuf::from(format!(
                    "docs/bench/reports/stream-{width}x{height}-{}.json",
                    source.as_label(),
                )),
                impaired => {
                    // The label names everything that changes the run so each
                    // matrix cell writes its own report file.
                    let mut label = impaired.as_label().to_string();
                    match args.adapt {
                        AdaptMode::Off => {}
                        AdaptMode::V1 => label.push_str("-adapt"),
                        AdaptMode::V2 => label.push_str("-v2"),
                    }
                    if args.fec != FecMode::Off {
                        label.push_str("-fec-");
                        label.push_str(&weaknet::fec_file_label(args.fec));
                    }
                    if args.cc != Cc::Cubic {
                        label.push('-');
                        label.push_str(args.cc.as_label());
                    }
                    if args.intra_refresh {
                        label.push_str("-ir");
                    }
                    PathBuf::from(format!(
                        "docs/bench/reports/stream-{width}x{height}-{}-{label}.json",
                        source.as_label(),
                    ))
                }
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
pub struct DirectoryArgs {
    /// How many register → lookup → connect → first-frame rounds to run,
    /// each with a fresh in-process server and impaired link.
    #[arg(long, default_value_t = 20)]
    pub runs: u32,
    /// How many blackout-and-recover rounds to run (M1); 0 skips the M1
    /// part.
    #[arg(long, default_value_t = 20)]
    pub keep_runs: u32,
    /// The blackout's length in seconds; 8 (the default) sits under the
    /// design's 10 s requirement.
    #[arg(long, default_value_t = 8)]
    pub cut_secs: u64,
    /// Report file; defaults to docs/bench/reports/phase2a-directory.json.
    #[arg(long)]
    pub report: Option<PathBuf>,
    /// Check the report against the M1/M5 floors; exit 1 on a miss.
    #[arg(long)]
    pub check: bool,
}

impl From<DirectoryArgs> for DirectoryOpts {
    fn from(args: DirectoryArgs) -> Self {
        Self {
            runs: args.runs,
            keep_runs: args.keep_runs,
            cut_secs: args.cut_secs,
            report: args
                .report
                .unwrap_or_else(|| PathBuf::from("docs/bench/reports/phase2a-directory.json")),
            check: args.check,
        }
    }
}

#[derive(Debug, Args)]
pub struct AudioArgs {
    /// Seconds of audio to run.
    #[arg(long, default_value_t = 10)]
    pub seconds: u64,
    /// The shim's per-datagram loss, in percent.
    #[arg(long, default_value_t = 2.0)]
    pub loss_pct: f64,
    /// The shim's one-way jitter span, in milliseconds.
    #[arg(long, default_value_t = 30)]
    pub jitter_ms: u64,
    /// The encoder's constant bitrate.
    #[arg(long, default_value_t = 64_000)]
    pub bitrate_bps: u32,
    /// Check the report against the M10 floor; exit 1 on a miss.
    #[arg(long)]
    pub check: bool,
}

impl From<AudioArgs> for AudioOpts {
    fn from(args: AudioArgs) -> Self {
        let check = args.check;
        Self {
            seconds: args.seconds,
            loss_pct: args.loss_pct,
            jitter_ms: args.jitter_ms,
            bitrate_bps: args.bitrate_bps,
            check,
        }
    }
}

#[derive(Debug, Args)]
pub struct TrueColorArgs {
    /// Number of dirty-tile desktop frames to measure per high-FPS loop.
    #[arg(long, default_value_t = 144)]
    pub frames: usize,
    /// Optional JSON report output path.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Check fidelity and high-FPS thresholds; exit 1 on a miss.
    #[arg(long)]
    pub check: bool,
}

impl From<TrueColorArgs> for TrueColorOpts {
    fn from(args: TrueColorArgs) -> Self {
        Self {
            frames: args.frames,
            out: args.out,
            check: args.check,
        }
    }
}

#[derive(Debug, Args)]
pub struct FileArgs {
    /// Sampling window of the report, seconds (the transfer itself runs to
    /// completion inside the scenario's bound).
    #[arg(long, default_value_t = 10)]
    pub seconds: u64,
    /// The synthetic file's size in MiB.
    #[arg(long, default_value_t = 256)]
    pub size_mb: u64,
    /// The capped link's rate in Mbps; the run is then one in-process
    /// scenario over `Profile::capped` and `--check` judges M3. Without it
    /// the two-process loopback scenario runs, recorded without a gate.
    #[arg(long)]
    pub cap_mbps: Option<u64>,
    /// Report file; defaults to
    /// docs/bench/reports/file-<loopback|capped-N>.json.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Check the report against the M3 gate; needs `--cap-mbps` (loopback
    /// has no link bandwidth to divide by); exit 1 on a miss.
    #[arg(long)]
    pub check: bool,
}

impl From<FileArgs> for FileOpts {
    fn from(args: FileArgs) -> Self {
        let cap_mbps = args.cap_mbps;
        Self {
            seconds: args.seconds,
            size_mb: args.size_mb,
            cap_mbps,
            out: args.out.unwrap_or_else(|| match cap_mbps {
                None => PathBuf::from("docs/bench/reports/file-loopback.json"),
                Some(cap) => PathBuf::from(format!("docs/bench/reports/file-capped-{cap}.json")),
            }),
            check: args.check,
        }
    }
}

/// The file scenario's child-role arguments: the ticket hand-off, the run
/// shape, and where the controller child puts its intermediate report.
#[derive(Debug, Args)]
pub struct FileChildArgs {
    /// Where the connection ticket is published (written via a .tmp file
    /// first, then renamed into place).
    #[arg(long)]
    pub ticket_file: PathBuf,
    /// Sampling window, seconds; the transfer runs to completion inside
    /// the scenario's bound.
    #[arg(long, default_value_t = 10)]
    pub seconds: u64,
    /// The synthetic file's size in MiB.
    #[arg(long, default_value_t = 256)]
    pub size_mb: u64,
    /// Where the controller child writes its intermediate report (the
    /// parent picks the throughput stage out of it and writes the final
    /// one). Unused by the controlled child.
    #[arg(long, default_value = "")]
    pub report: PathBuf,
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
    /// Upper bound on the frames the capture hands over, fps; 0 (the
    /// default) is no cap.
    #[arg(long, default_value_t = 0)]
    pub fps_cap: u32,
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
            validate_stream(&opts)?;
            let impaired = opts.impaired;
            let report = match impaired {
                ImpairedProfile::None => stream::run_stream(opts.clone())?,
                _ => weaknet::run_weaknet(&weaknet::WeakNetOpts::from(&opts))?,
            };
            stream::print_table(&report);
            if opts.check {
                // The synthetic source is gated on the design's 4K exit
                // condition (35 ms median on a synthetic source, section 8
                // step 1) plus its p99/fps initial values - not on the
                // 1080p gate the other sources run against.
                let result = match impaired {
                    ImpairedProfile::None => {
                        let thresholds = if opts.source == Source::Synth {
                            BenchThresholds::synth_4k()
                        } else {
                            BenchThresholds::default()
                        };
                        check_stream(&report, &thresholds)
                    }
                    // The impaired gates read the run's own profile, adapt mode, and CC.
                    _ => weaknet::check_weaknet(&report, impaired, opts.adapt, opts.cc),
                };
                match result {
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
        Command::Audio(args) => {
            let opts = AudioOpts::from(args);
            let check = opts.check;
            let report = audio::run_audio(opts)?;
            audio::print_report(&report);
            if check {
                match check_audio(&report) {
                    Ok(()) => Ok(0),
                    Err(miss) => {
                        println!("{miss}");
                        Ok(1)
                    }
                }
            } else {
                Ok(0)
            }
        }
        Command::File(args) => {
            let opts = FileOpts::from(args);
            // --check 没有限速值就报错退出（回环没有"链路带宽"可除）：
            // 在起任何子进程之前拦下。
            if opts.check && opts.cap_mbps.is_none() {
                return Err("`file --check` needs `--cap-mbps N`: the gate judges \
                            a run against 90% of its capped link, and the \
                            two-process loopback scenario has no link bandwidth \
                            to divide by"
                    .to_string());
            }
            let report = run_file(&opts)?;
            stream::print_table(&report);
            if opts.check {
                let cap = opts.cap_mbps.unwrap_or_default();
                match check_file(&report, cap) {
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
        Command::FileControlled(args) => file::run_file_controlled(args).map(|()| 0),
        Command::FileController(args) => file::run_file_controller(args).map(|()| 0),
        Command::Directory(args) => {
            let opts = DirectoryOpts::from(args);
            let report = directory::run_directory(&opts)?;
            stream::print_table(&report);
            if opts.check {
                match directory::check_directory(&report) {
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
        Command::TrueColor(args) => {
            let opts = TrueColorOpts::from(args);
            let check = opts.check;
            let report = true_color::run_true_color(opts)?;
            true_color::print_report(&report);
            if check {
                match true_color::check_true_color(&report) {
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
