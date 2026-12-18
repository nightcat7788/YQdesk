//! The `first-frame` scenario: one `_controlled` child accepts `runs`
//! sequential connections while `runs` `_controller` children run one
//! after another (each with `--seconds 2`); the per-run `first_frame_ms`
//! samples are aggregated into one `first_frame_ms` stage (p50/p95/p99
//! via `Samples`), written to `--out`.
//!
//! Between two runs the parent gives the controlled side a short grace
//! period: it deletes the previous ticket and publishes a fresh one the
//! moment the previous connection closes, so by the time the next
//! controller polls for the file, the stale-token window is long gone.
//! A controller that nonetheless reads a stale ticket would be rejected
//! with `BadToken` — a clean, visible failure, never a hang.

use std::time::Duration;

use serde_json::Value;
use yq_core::stats::{Samples, StageStat};

use crate::report::{NETWORK_LABEL, Report, write_json};
use crate::stream::{
    ChildGuard, Source, WorkDirGuard, child_notes, controlled_command, controller_command,
    create_parent_dirs, ensure_stage_measured, ensure_success, load_note, parse_report_json,
    resolve_bench_exe, stage_p50,
};
use crate::{ControlledArgs, ControllerArgs};

/// Everything one `first-frame` run needs; `skip_quiet_window` exists only
/// for tests (the CLI never sets it).
#[derive(Debug, Clone)]
pub struct FirstFrameOpts {
    pub runs: u32,
    pub out: std::path::PathBuf,
    pub check: bool,
    pub skip_quiet_window: bool,
}

/// The first-frame scenario films the scene window at a fixed size and
/// bitrate (`FirstFrameOpts` carries no size knobs): small enough for the
/// first frame to stay representative of a session start.
const FIRST_FRAME_WIDTH: u16 = 1280;
const FIRST_FRAME_HEIGHT: u16 = 720;
const FIRST_FRAME_BITRATE_KBPS: u32 = 4000;
const FIRST_FRAME_SECONDS: u64 = 2;

/// Runs the whole first-frame scenario. No printing (the caller owns the
/// table).
pub fn run_first_frame(opts: FirstFrameOpts) -> Result<Report, String> {
    if opts.runs == 0 {
        return Err("first-frame needs at least one run".to_string());
    }
    let load = load_note(opts.skip_quiet_window);
    let bench_exe = resolve_bench_exe()?;
    let work = WorkDirGuard::create()?;
    let ticket = work.path().join("ticket.txt");
    create_parent_dirs(&opts.out)?;

    let mut children = ChildGuard::default();
    children.spawn(
        controlled_command(
            &bench_exe,
            &ControlledArgs {
                ticket_file: ticket.clone(),
                seconds: FIRST_FRAME_SECONDS,
                width: FIRST_FRAME_WIDTH,
                height: FIRST_FRAME_HEIGHT,
                bitrate_kbps: FIRST_FRAME_BITRATE_KBPS,
                source: Source::Scene,
                runs: opts.runs,
            },
        )?
        .env("YQ_BENCH_LOAD_NOTE", &load)
        .env("YQ_BENCH_SOURCE", Source::Scene.as_label()),
    )?;
    std::thread::sleep(crate::stream::CHILD_GRACE);

    let mut samples = Samples::new();
    let mut base_notes: Option<Vec<String>> = None;
    let mut run_notes = Vec::new();
    // 第一轮子报告的环境快照进最终报告（评审 A3，与 stream 报告一致）。
    let mut env = Value::Null;

    for run in 1..=opts.runs {
        let child_report = work.path().join(format!("controller-run-{run}.json"));
        children.spawn(
            controller_command(
                &bench_exe,
                &ControllerArgs {
                    ticket_file: ticket.clone(),
                    seconds: FIRST_FRAME_SECONDS,
                    report: child_report.clone(),
                    no_window_exclusion: false,
                },
            )?
            .env("YQ_BENCH_LOAD_NOTE", &load)
            .env("YQ_BENCH_SOURCE", Source::Scene.as_label()),
        )?;

        // 每个控制器一轮：上限 秒数 + 60 秒；guard 的 Drop 保证它不留后患。
        let status = children.wait_last(
            Duration::from_secs(FIRST_FRAME_SECONDS + 60),
            &format!("the run {run} controller child"),
        )?;
        ensure_success(status, &format!("the run {run} controller child"))?;

        let text = std::fs::read_to_string(&child_report)
            .map_err(|e| format!("reading {}: {e}", child_report.display()))?;
        let child = parse_report_json(&text)?;
        // 没有一帧渲染出来就没有测量可言（评审 A1）：first_frame_ms 缺失或
        // count == 0 都按运行失败处理。
        ensure_stage_measured(&child, "first_frame_ms")?;
        let first_frame_ms = stage_p50(&child, "first_frame_ms")?;
        samples.push(first_frame_ms);
        if base_notes.is_none() {
            base_notes = Some(child_notes(&child)?);
            env = child.get("env").cloned().unwrap_or(Value::Null);
        }
        run_notes.push(format!("first_frame run {run}: {first_frame_ms:.1} ms"));
    }

    // 最后一个控制器退出后，被控端还在收尾最后一轮发送：等它退出。
    let status = children.wait_last(
        Duration::from_secs(u64::from(opts.runs) * (FIRST_FRAME_SECONDS + 60)),
        "the controlled child",
    )?;
    ensure_success(status, "the controlled child")?;

    let mut notes = base_notes.ok_or("no child report was produced")?;
    notes.extend(run_notes);
    let report = Report {
        title: format!(
            "first-frame {FIRST_FRAME_WIDTH}x{FIRST_FRAME_HEIGHT} scene loopback {} runs",
            opts.runs,
        ),
        env,
        network_label: NETWORK_LABEL.to_string(),
        // 首帧报告只有 first_frame_ms 一个阶段。
        stages: vec![StageStat::new("first_frame_ms", "ms", &samples)],
        notes,
    };
    write_json(&opts.out, &report).map_err(|e| format!("writing {}: {e}", opts.out.display()))?;
    Ok(report)
}
