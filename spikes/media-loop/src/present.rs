//! `--mode present`: measure the on-screen presentation path. The decoded
//! frame arrives as an NV12 D3D11 texture; the presenter converts it to
//! BGRA/RGBA on the GPU, gets it to the window, and shows it. Two routes
//! exist:
//! - `wgpu-slint` (Task 9): into a wgpu texture handed to a Slint UI
//!   thread (route-dependent, see [`present_wgpu::ImportRoute`]),
//! - `d3d11` (Task 10): straight into a flip-model swap chain's back
//!   buffer, `Present1` shows it (see [`present_d3d11`]).
//!
//! Both run through the same loop and measure the same four stages:
//! - `present_import_ms`: conversion + import-or-upload (everything until
//!   the pixels are accessible to the presenter's display path),
//! - `present_submit_ms`: handing the frame over to that path (enqueue
//!   only; the actual on-screen work may happen asynchronously),
//! - `present_call_ms`: the duration of the `present()` call itself
//!   (import + submit together),
//! - `present_interval_ms`: the gap between consecutive `present()` calls,
//!   measured start-to-start from the second frame on, so it includes the
//!   per-frame synthetic NV12 synthesis and upload that precede each call.

use std::error::Error;
use std::time::Instant;

use spike_common::{Report, Samples, StageStat, collect_env, now_ms, write_json};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    ID3D11Device, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

use crate::args::Args;
use crate::d3d11;
use crate::present_d3d11::D3d11Presenter;
use crate::present_wgpu::{self, WgpuSlintPresenter};

/// Per-frame timing of one present: whether the frame reached wgpu without
/// a CPU round trip, the import-or-upload stage, and the submit stage.
pub struct PresentTiming {
    pub zero_copy: bool,
    pub import_or_upload_ms: f64,
    pub submit_ms: f64,
}

/// The present implementations this mode can drive. Both variants are
/// small throwaway structs moved by value through `run_present`; boxing
/// the larger one would only add indirection to a measurement spike.
#[allow(clippy::large_enum_variant)]
pub enum Presenter {
    WgpuSlint(WgpuSlintPresenter),
    D3d11(D3d11Presenter),
}

impl Presenter {
    pub fn present(&mut self, nv12: &ID3D11Texture2D) -> Result<PresentTiming, String> {
        match self {
            Presenter::WgpuSlint(p) => p.present(nv12),
            Presenter::D3d11(p) => p.present(nv12),
        }
    }

    /// False once the user closed the presenter window.
    pub fn pump_events(&mut self) -> bool {
        match self {
            Presenter::WgpuSlint(p) => p.pump_events(),
            Presenter::D3d11(p) => p.pump_events(),
        }
    }

    pub fn screenshot(&self, path: &std::path::Path) -> Result<(), String> {
        match self {
            Presenter::WgpuSlint(p) => p.screenshot(path),
            Presenter::D3d11(p) => p.screenshot(path),
        }
    }

    pub fn set_stats(&self, stats: String) {
        match self {
            Presenter::WgpuSlint(p) => p.set_stats(stats),
            // The direct D3D11 window has no UI toolkit, hence no text
            // overlay; the progress line on stdout carries the same info.
            Presenter::D3d11(_) => {
                let _ = stats;
            }
        }
    }
}

/// Creates an RGBA (`DXGI_FORMAT_R8G8B8A8_UNORM`) texture. The present
/// path converts NV12 into this format because Slint's `Image::try_from`
/// accepts only Rgba8 textures, unlike the BGRA capture path.
pub fn create_rgba_texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    bind: D3D11_BIND_FLAG,
    misc: D3D11_RESOURCE_MISC_FLAG,
) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: misc.0 as u32,
    };
    let mut tex = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    tex.ok_or_else(|| windows::core::Error::new(E_FAIL, "CreateTexture2D returned no texture"))
}

/// `--mode present`: run the selected presenter for `--seconds` at 60
/// synthetic frames per second and report the stage stats. Both presenters
/// (`--present wgpu-slint`, `--present d3d11`) run through this same loop;
/// only construction and the report notes differ. The window is closed
/// before the report is written.
pub fn run_present(args: &Args) -> Result<(), Box<dyn Error>> {
    let (w, h) = (args.width, args.height);

    let gpu = d3d11::pick_render_gpu()?;
    let adapter_name = d3d11::adapter_name(&gpu.adapter);
    println!(
        "render gpu: {adapter_name} (vendor 0x{:04x}, device 0x{:04x})",
        gpu.adapter.VendorId, gpu.adapter.DeviceId
    );

    // Presenter-specific pieces: the report title, the label shown in the
    // per-minute overlay line, and the notes that describe the route and
    // this presenter's stage semantics (appended after the common notes).
    let (mut presenter, title, stats_label, presenter_notes) = match args.present.as_str() {
        "wgpu-slint" => {
            let p = WgpuSlintPresenter::new(&gpu, w, h)?;
            let route = p.import_route();
            let detail = p.route_detail();
            println!(
                "present route: {:?}, zero_copy={}",
                route,
                route == present_wgpu::ImportRoute::HalDx12Shared
            );
            let notes = vec![
                format!(
                    "import route: {:?}{}",
                    route,
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(" (hal route blocked by: {detail})")
                    }
                ),
                // Load provenance, shared with `--mode loop` (overridable
                // per run via MEDIA_LOOP_LOAD_NOTE).
                crate::loop_run::load_note(),
                "present_import_ms covers the NV12->RGBA video-processor Blt plus \
                 the import or upload step; on the zero-copy route it includes the \
                 D3D11 flush-wait and the wgpu poll that serializes against the \
                 previous Slint render, on the CPU route it includes readback plus \
                 Queue::write_texture"
                    .to_string(),
                "present_submit_ms is the enqueue cost of handing the wgpu texture \
                 to the Slint UI thread; the actual Slint render and swapchain \
                 present happen asynchronously on the UI thread"
                    .to_string(),
                "present_call_ms is the duration of the present() call itself \
                 (import + submit stages together)"
                    .to_string(),
                "present_interval_ms is the gap between consecutive present() \
                 calls, measured start-to-start (first frame has no predecessor, \
                 so its count is one less); it includes the per-frame synthetic \
                 NV12 synthesis and upload that precede each call; the loop is \
                 not vsync-locked"
                    .to_string(),
                "cross-API sync is CPU-side only (D3D11 fence flush + wgpu device \
                 poll); a shared D3D12 fence would be the production-grade barrier"
                    .to_string(),
            ];
            (
                Presenter::WgpuSlint(p),
                format!("media-loop present wgpu-slint {w}x{h}"),
                format!("{route:?}"),
                notes,
            )
        }
        "d3d11" => {
            let p = D3d11Presenter::new(&gpu, w, h)?;
            println!("present route: D3D11 flip-model swap chain, zero_copy=true");
            // If the screen clamped the window below the requested frame,
            // record what the window actually got (the swap chain keeps the
            // requested size; DXGI_SCALING_STRETCH bridges the difference).
            let mut notes = Vec::new();
            if let Some((cw, ch)) = p.clamped_client() {
                notes.push(format!(
                    "window client area clamped by the screen to {cw}x{ch}; \
                     the swap chain keeps {w}x{h} and DXGI_SCALING_STRETCH \
                     fits it to the window"
                ));
            }
            notes.extend([
                // Load provenance, shared with `--mode loop` (overridable
                // per run via MEDIA_LOOP_LOAD_NOTE).
                crate::loop_run::load_note(),
                "present_import_ms covers the NV12->BGRA video-processor blt \
                 into the swap chain back buffer (GetBuffer(0) each frame) \
                 plus a D3D11 flush-and-wait, so like the Slint route it is \
                 a completion cost: the blt has finished on the GPU when the \
                 import timestamp is taken"
                    .to_string(),
                "present_submit_ms is the duration of the \
                 IDXGISwapChain1::Present1(0, 0) call (sync interval 0); \
                 measured on this stack it returns without blocking on the \
                 compositor, so the loop is not vsync-paced (a display-paced \
                 loop would need sync interval 1 or a frame-latency \
                 waitable object)"
                    .to_string(),
                "present_call_ms is the duration of the present() call itself \
                 (import + submit stages together)"
                    .to_string(),
                "present_interval_ms is the gap between consecutive present() \
                 calls, measured start-to-start (first frame has no predecessor, \
                 so its count is one less); it includes the per-frame synthetic \
                 NV12 synthesis and upload that precede each call; the brief \
                 expected a flip-model-back-pressure-paced ~16.7 ms median, but \
                 the measured loop runs free at a ~5-6 ms median, qualitatively \
                 the same as the Slint/wgpu loop of Task 9"
                    .to_string(),
                "the frame never leaves GPU memory on this route: NV12 texture \
                 -> BGRA back buffer -> flip-model present, all on one D3D11 \
                 device, so no cross-API sync exists here at all"
                    .to_string(),
            ]);
            (
                Presenter::D3d11(p),
                format!("media-loop present d3d11 {w}x{h}"),
                "D3D11 flip".to_string(),
                notes,
            )
        }
        other => {
            return Err(
                format!("unknown --present {other:?}; supported: wgpu-slint, d3d11").into(),
            );
        }
    };

    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let nv12_tex = d3d11::create_nv12_texture(&gpu.device, w, h, none, misc)?;

    let frames = args.seconds * 60;
    let mut import = Samples::new();
    let mut submit = Samples::new();
    let mut call = Samples::new();
    let mut interval = Samples::new();
    let mut closed_early = false;
    let mut zero_copy = false;
    let mut prev_present_start: Option<Instant> = None;

    for frame in 0..frames {
        // CPU-side pattern synthesis and the NV12 upload are the frame
        // source, outside the present stages (same shape as --mode convert).
        // They sit between two present() calls, so they show up in
        // present_interval_ms, not in the per-call stages.
        let pattern = crate::synth::make_nv12_pattern(w, h, frame);
        d3d11::upload_bytes(&gpu.context, &nv12_tex, &pattern, w)?;

        if frame % 60 == 0 {
            presenter.set_stats(format!(
                "{w}x{h}  frame {frame}/{frames}  route: {stats_label}"
            ));
        }

        let t0 = Instant::now();
        // The interval stage is the gap between consecutive present()
        // starts (the brief's 相邻两次 present 的间隔); the first frame has
        // no predecessor, so it contributes no interval sample.
        if let Some(prev) = prev_present_start {
            interval.push(now_ms(prev));
        }
        prev_present_start = Some(t0);

        let timing = match presenter.present(&nv12_tex) {
            Ok(t) => t,
            Err(e) => {
                // The window was closed (or the UI thread is gone): end the
                // run early and keep the samples collected so far.
                println!("present: {e}; ending the run at frame {frame}");
                break;
            }
        };
        let call_ms = now_ms(t0);
        if !presenter.pump_events() {
            closed_early = true;
        }

        if frame == 0 {
            zero_copy = timing.zero_copy;
        }
        import.push(timing.import_or_upload_ms);
        submit.push(timing.submit_ms);
        call.push(call_ms);

        if closed_early {
            println!("present: window closed by user at frame {frame}");
            break;
        }
    }

    // Close the window and join the UI thread before writing the report.
    drop(presenter);

    let stages = vec![
        StageStat::new("present_import_ms", "ms", &import),
        StageStat::new("present_submit_ms", "ms", &submit),
        StageStat::new("present_call_ms", "ms", &call),
        StageStat::new("present_interval_ms", "ms", &interval),
    ];
    let env = collect_env();
    let on_ac = env.get("on_ac").and_then(|v| v.as_bool()).unwrap_or(false);
    let window_desc = if args.present == "d3d11" {
        "Win32 (CreateWindowExW)"
    } else {
        "Slint/winit"
    };
    // Common notes first (identical for every presenter), then the
    // presenter's route and stage-definition notes.
    let mut notes = vec![
        format!(
            "resolution: {w}x{h}, frames: {} (seconds x 60 fps), window: {w}x{h} {window_desc}, non-topmost",
            import.len()
        ),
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
        format!("zero_copy: {zero_copy}"),
    ];
    notes.extend(presenter_notes);
    if closed_early {
        notes.push("run ended early: the user closed the window".to_string());
    }

    let report = Report {
        title,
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
            "{:<22} n={} p50={:.3?}ms p95={:.3?}ms mean={:.3?}ms",
            s.name, s.count, s.p50, s.p95, s.mean
        );
    }
    println!("report: {}", args.out.display());
    Ok(())
}
