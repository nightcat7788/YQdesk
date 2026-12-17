//! CLI arguments for the media-loop binary.

use std::path::PathBuf;

use clap::Parser;

/// Flags of every measurement mode. A field is read only by the modes that
/// need it, so some are unused until the later modes of the phase 0 plan land.
#[allow(dead_code)]
#[derive(Parser, Debug)]
#[command(about = "Phase 0 media-loop prototype: per-stage latency of the Windows media pipeline")]
pub struct Args {
    /// What to measure: `synthetic`, `capture`, `convert`, `encode`, `decode`,
    /// `present`, `loop`. Each task of the phase 0 plan adds one.
    #[arg(long, default_value = "synthetic")]
    pub mode: String,

    /// Frame width in pixels.
    #[arg(long, default_value_t = 1920)]
    pub width: u32,

    /// Frame height in pixels.
    #[arg(long, default_value_t = 1080)]
    pub height: u32,

    /// Number of frames to measure (modes that count frames).
    #[arg(long, default_value_t = 600)]
    pub frames: u32,

    /// Where to write the JSON report.
    #[arg(long)]
    pub out: PathBuf,

    /// Frame source for the modes that need one: `wgc`, `dxgi`, `synthetic`.
    #[arg(long, default_value = "wgc")]
    pub source: String,

    /// How long to measure, in seconds (modes that run for a duration).
    #[arg(long, default_value_t = 10)]
    pub seconds: u32,

    /// Which monitor to capture, by index.
    #[arg(long, default_value_t = 0)]
    pub monitor: u32,

    /// Capture pacing for `--mode capture`: `fixed` ticks the animation
    /// every 2ms; `dwmflush` paces one animation tick plus a 1ms-timeout
    /// poll cycle per DwmFlush-completed compositor frame.
    #[arg(long, default_value = "fixed")]
    pub tick: String,

    /// Video codec: `h264`, `hevc`, `av1`.
    #[arg(long, default_value = "h264")]
    pub codec: String,

    /// Target bitrate for the encoder, in kbit/s.
    #[arg(long, default_value_t = 6000)]
    pub bitrate_kbps: u32,

    /// Keyframe interval in frames.
    #[arg(long, default_value_t = 30)]
    pub gop: u32,

    /// Encode mode: append every encoded frame to this file.
    #[arg(long)]
    pub dump: Option<PathBuf>,

    /// Decode mode: read encoded frames from this file.
    #[arg(long)]
    pub input: Option<PathBuf>,

    /// Present mode: `wgpu-slint`, `d3d11`.
    #[arg(long, default_value = "wgpu-slint")]
    pub present: String,
}
