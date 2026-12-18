//! media-loop CLI entry. `--mode` selects what to measure; every mode lives in
//! its own module so the modes can be built and reviewed independently.
//! `--mode synthetic` measures what it costs to move one synthetic frame
//! between GPU memory and CPU memory: one BGRA upload and two readbacks (NV12
//! and BGRA) per frame, each stage timed through a full GPU flush-and-wait so
//! the numbers are completion costs.

use std::error::Error;
use std::time::Instant;

use clap::Parser;
use spike_common::{Report, Samples, StageStat, collect_env, now_ms, write_json};

use media_loop::args::Args;
use media_loop::capture;
use media_loop::color;
use media_loop::d3d11;
use media_loop::gpu_wait::gpu_flush_and_wait;
use media_loop::synth;

fn main() {
    let args = Args::parse();
    if let Err(e) = run(&args) {
        eprintln!("media-loop: {e}");
        std::process::exit(1);
    }
}

/// Dispatches one `--mode` value. A new mode is one new arm placed right
/// before the fallback, calling into its own module.
fn run(args: &Args) -> Result<(), Box<dyn Error>> {
    match args.mode.as_str() {
        "synthetic" => run_synthetic(args),
        "capture" => capture::run_capture(args),
        "convert" => color::run_convert(args),
        "encode" => media_loop::encoder::run_encode(args),
        "encode-pipeline" => media_loop::encoder::run_encode_pipeline(args),
        "decode" => media_loop::decoder::run_decode(args),
        "present" => media_loop::present::run_present(args),
        "loop" => media_loop::loop_run::run_loop(args),
        other => return Err(format!("unknown mode {other:?}").into()),
    }
}

fn run_synthetic(args: &Args) -> Result<(), Box<dyn Error>> {
    let (w, h) = (args.width, args.height);

    let gpu = d3d11::pick_render_gpu()?;
    let adapter_name = d3d11::adapter_name(&gpu.adapter);
    println!(
        "render gpu: {} (vendor 0x{:04x}, device 0x{:04x})",
        adapter_name, gpu.adapter.VendorId, gpu.adapter.DeviceId
    );

    let (none, misc) = (
        windows::Win32::Graphics::Direct3D11::D3D11_BIND_FLAG(0),
        windows::Win32::Graphics::Direct3D11::D3D11_RESOURCE_MISC_FLAG(0),
    );
    let bgra_tex = d3d11::create_bgra_texture(&gpu.device, w, h, none, misc)?;
    let nv12_tex = d3d11::create_nv12_texture(&gpu.device, w, h, none, misc)?;

    // Give the NV12 texture real content once, so the readback stage moves
    // data that actually lives in GPU memory.
    let nv12_seed = synth::make_nv12_pattern(w, h, 0);
    d3d11::upload_bytes(&gpu.context, &nv12_tex, &nv12_seed, w)?;
    gpu_flush_and_wait(&gpu.context)?;

    let mut upload_bgra = Samples::new();
    let mut readback_nv12 = Samples::new();
    let mut readback_bgra = Samples::new();

    for frame in 0..args.frames {
        // Stage 1: CPU -> GPU. Pattern synthesis is CPU work and stays
        // outside the timer; the timer covers the upload plus GPU completion.
        let bgra_data = synth::make_bgra_pattern(w, h, frame);
        let t0 = Instant::now();
        d3d11::upload_bytes(&gpu.context, &bgra_tex, &bgra_data, w * 4)?;
        gpu_flush_and_wait(&gpu.context)?;
        upload_bgra.push(now_ms(t0));

        // Stage 2: GPU -> CPU for the NV12 frame (Y + interleaved UV).
        let t0 = Instant::now();
        let _back = d3d11::readback_bytes(&gpu.context, &nv12_tex, w, h * 3 / 2)?;
        gpu_flush_and_wait(&gpu.context)?;
        readback_nv12.push(now_ms(t0));

        // Stage 3: GPU -> CPU for the BGRA frame uploaded in stage 1.
        let t0 = Instant::now();
        let _back = d3d11::readback_bytes(&gpu.context, &bgra_tex, w * 4, h)?;
        gpu_flush_and_wait(&gpu.context)?;
        readback_bgra.push(now_ms(t0));
    }

    let stages = vec![
        StageStat::new("upload_bgra_ms", "ms", &upload_bgra),
        StageStat::new("readback_nv12_ms", "ms", &readback_nv12),
        StageStat::new("readback_bgra_ms", "ms", &readback_bgra),
    ];
    let env = collect_env();
    let on_ac = env.get("on_ac").and_then(|v| v.as_bool()).unwrap_or(false);
    let notes = vec![
        format!("resolution: {w}x{h}, frames: {}", args.frames),
        format!(
            "render adapter: {adapter_name} (vendor 0x{:04x})",
            gpu.adapter.VendorId
        ),
        format!("power: {}", if on_ac { "AC" } else { "battery or unknown" }),
        format!(
            "build profile: {}",
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
        ),
        "each stage's timer includes gpu_flush_and_wait, so values are full \
         completion costs (CPU->GPU or GPU->CPU), not enqueue costs"
            .to_string(),
    ];
    let report = Report {
        title: format!("media-loop synthetic {w}x{h}"),
        env,
        network_label: "none".to_string(),
        stages,
        notes,
    };
    if let Some(parent) = args.out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_json(&args.out, &report)?;

    for s in &report.stages {
        println!(
            "{:<18} n={} p50={:.3?}ms p95={:.3?}ms mean={:.3?}ms",
            s.name, s.count, s.p50, s.p95, s.mean
        );
    }
    println!("report: {}", args.out.display());
    Ok(())
}
