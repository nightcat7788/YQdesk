//! CLI arguments for the media-loop binary.

use std::path::PathBuf;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(about = "Phase 0 media-loop prototype: measures the CPU<->GPU frame copy cost")]
pub struct Args {
    /// What to measure. Only `synthetic` exists today.
    #[arg(long, default_value = "synthetic")]
    pub mode: String,

    /// Frame width in pixels.
    #[arg(long, default_value_t = 1920)]
    pub width: u32,

    /// Frame height in pixels.
    #[arg(long, default_value_t = 1080)]
    pub height: u32,

    /// Number of frames to measure.
    #[arg(long, default_value_t = 600)]
    pub frames: u32,

    /// Where to write the JSON report.
    #[arg(long)]
    pub out: PathBuf,
}
