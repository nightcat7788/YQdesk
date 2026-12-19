//! The `first-frame` scenario: one `_controlled` child accepts `runs`
//! sequential connections while `runs` `_controller` children run one
//! after another (each with `--seconds 2`); the per-run `first_frame_ms`
//! samples are aggregated into one `first_frame_ms` stage (p50/p95/p99
//! via `Samples`), written to `--out`.
//!
//! Each controller child report also carries the breakdown of
//! `first_frame_ms` (the `ff_*` stages, see `crate::controller`); the
//! per-run breakdowns are collected across runs and reported as two
//! notes next to the per-run notes. The final report keeps exactly one
//! stage — `first_frame_ms` — the breakdown only appears in the notes
//! (medians over the runs, via `Samples`).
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

use crate::controller::{COMPOSITOR_NOTE_PREFIX, UNPACED_NOTE};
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
    // 同 `run_stream`：显示器亮着的整个场景才算数（见 `display` 模块），等安静
    // 窗口之前就唤醒并保持。
    let (_display, display_note) = crate::display::DisplayOn::keep_on();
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
        .env("YQ_BENCH_DISPLAY_NOTE", &display_note)
        .env("YQ_BENCH_SOURCE", Source::Scene.as_label()),
    )?;
    std::thread::sleep(crate::stream::CHILD_GRACE);

    let mut samples = Samples::new();
    let mut connect = Samples::new();
    let mut decoder = Samples::new();
    let mut start = Samples::new();
    let mut stream = Samples::new();
    let mut before_t0 = Samples::new();
    let mut base_notes: Option<Vec<String>> = None;
    let mut run_notes = Vec::new();
    // 每一轮各自的合成器备注：最终报告只带第一轮的子备注，其余轮次靠这里记住。
    let mut unpaced_runs = Vec::new();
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
            .env("YQ_BENCH_DISPLAY_NOTE", &display_note)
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
        // 首帧存在则五个分解阶段都存在（ff_stream_ms 随 first_frame_ms 一起
        // 写入，见 build_report）；这里逐轮收集中位数用的样本。
        let breakdown = parse_first_frame_breakdown(&child)?;
        connect.push(breakdown.connect_ms);
        decoder.push(breakdown.decoder_ms);
        start.push(breakdown.start_ms);
        stream.push(breakdown.stream_ms);
        before_t0.push(breakdown.before_t0_ms);
        let notes = child_notes(&child)?;
        if base_notes.is_none() {
            base_notes = Some(notes.clone());
            env = child.get("env").cloned().unwrap_or(Value::Null);
        }
        if notes.iter().any(|note| note.starts_with(UNPACED_NOTE)) {
            unpaced_runs.push(run);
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
    settle_compositor_line(&mut notes, &unpaced_runs, opts.runs);
    notes.extend(run_notes);
    notes.extend(first_frame_breakdown_notes(
        &connect, &decoder, &start, &stream, &before_t0, opts.runs,
    ));
    let report = Report {
        title: format!(
            "first-frame {FIRST_FRAME_WIDTH}x{FIRST_FRAME_HEIGHT} scene loopback {} runs",
            opts.runs,
        ),
        env,
        network_label: NETWORK_LABEL.to_string(),
        // 首帧报告只有 first_frame_ms 一个阶段；分解只出现在备注里。
        stages: vec![StageStat::new("first_frame_ms", "ms", &samples)],
        notes,
    };
    write_json(&opts.out, &report).map_err(|e| format!("writing {}: {e}", opts.out.display()))?;
    Ok(report)
}

/// One run's first-frame breakdown as parsed from the controller child's
/// report: one sample per stage, all in ms (the stage definitions and
/// their boundaries are documented in `crate::controller`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct FirstFrameBreakdown {
    connect_ms: f64,
    decoder_ms: f64,
    start_ms: f64,
    stream_ms: f64,
    before_t0_ms: f64,
}

/// Parses the breakdown stages out of a controller child report.
fn parse_first_frame_breakdown(child: &Value) -> Result<FirstFrameBreakdown, String> {
    Ok(FirstFrameBreakdown {
        connect_ms: stage_p50(child, "ff_connect_ms")?,
        decoder_ms: stage_p50(child, "ff_decoder_ms")?,
        start_ms: stage_p50(child, "ff_start_ms")?,
        stream_ms: stage_p50(child, "ff_stream_ms")?,
        before_t0_ms: stage_p50(child, "ff_before_t0_ms")?,
    })
}

/// The final report's `compositor:` line for `runs` first-frame runs whose
/// children reported `unpaced_runs` (pure). Only the first run's child
/// notes reach the final report, so the parent speaks for every run: while
/// every run stayed inside the refresh the first run's line stands, and as
/// soon as one did not, a line naming those runs replaces it — one run
/// with nothing pacing the compositor voids the scenario.
fn settle_compositor_line(notes: &mut Vec<String>, unpaced_runs: &[u32], runs: u32) {
    if unpaced_runs.is_empty() {
        return;
    }
    notes.retain(|note| !note.starts_with(COMPOSITOR_NOTE_PREFIX));
    let listed = unpaced_runs
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let runs_word = if unpaced_runs.len() == 1 {
        "run"
    } else {
        "runs"
    };
    notes.push(format!(
        "{UNPACED_NOTE}: {runs_word} {listed} of the {runs} runs outpaced the display's \
         refresh — nothing paced the compositor in them; the numbers do not count"
    ));
}

/// The two breakdown notes for the final report, next to the per-run
/// notes: medians over the runs, computed with `Samples`.
fn first_frame_breakdown_notes(
    connect: &Samples,
    decoder: &Samples,
    start: &Samples,
    stream: &Samples,
    before_t0: &Samples,
    runs: u32,
) -> Vec<String> {
    let median = |samples: &Samples| samples.percentile(50.0).unwrap_or(f64::NAN);
    vec![
        format!(
            "first-frame breakdown (medians over {runs} runs): connect {:.1} ms, \
             decoder {:.1} ms, start {:.1} ms, stream {:.1} ms",
            median(connect),
            median(decoder),
            median(start),
            median(stream),
        ),
        format!(
            "before t0, not in first_frame_ms: window rendered once (overlay \
             text included) and excluded from capture after {:.1} ms \
             (medians over {runs} runs)",
            median(before_t0),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yq_core::stats::Samples;

    use super::{
        FirstFrameBreakdown, UNPACED_NOTE, first_frame_breakdown_notes,
        parse_first_frame_breakdown, settle_compositor_line,
    };

    /// The controller children's own `compositor:` lines of runs two and
    /// on never reach the final report, so the parent speaks for every
    /// run: with every run inside the refresh the first run's line stands
    /// unchanged, otherwise one line replaces it and names the runs that
    /// outpaced the display.
    #[test]
    fn the_compositor_line_covers_every_run() {
        let first_run = vec![
            "present mode: Immediate".to_string(),
            "compositor: 58 compositions in the busiest second on a display reported as \
             60 Hz (not more than it refreshes)"
                .to_string(),
            "display: held on by the bench for this run (…)".to_string(),
        ];
        let mut notes = first_run.clone();
        settle_compositor_line(&mut notes, &[], 5);
        assert_eq!(notes, first_run);

        settle_compositor_line(&mut notes, &[3], 5);
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert_eq!(notes[0], first_run[0]);
        assert_eq!(notes[1], first_run[2]);
        assert!(notes[2].starts_with(UNPACED_NOTE), "{}", notes[2]);
        assert!(notes[2].contains("run 3 of the 5 runs"), "{}", notes[2]);

        let mut notes = first_run;
        settle_compositor_line(&mut notes, &[2, 4], 5);
        assert!(notes[2].contains("runs 2, 4 of the 5 runs"), "{}", notes[2]);
    }

    /// A controller child report with the five breakdown stages: every
    /// value is read from the stage's p50.
    #[test]
    fn parse_reads_the_breakdown_stages() {
        let child = json!({
            "stages": [
                {"name": "first_frame_ms", "unit": "ms", "count": 1, "p50": 41.0},
                {"name": "ff_connect_ms", "unit": "ms", "count": 1, "p50": 5.0},
                {"name": "ff_decoder_ms", "unit": "ms", "count": 1, "p50": 6.0},
                {"name": "ff_start_ms", "unit": "ms", "count": 1, "p50": 7.0},
                {"name": "ff_stream_ms", "unit": "ms", "count": 1, "p50": 23.0},
                {"name": "ff_before_t0_ms", "unit": "ms", "count": 1, "p50": 620.0},
                {"name": "glass_to_glass_ms", "unit": "ms", "count": 9, "p50": 12.0},
            ]
        });
        assert_eq!(
            parse_first_frame_breakdown(&child),
            Ok(FirstFrameBreakdown {
                connect_ms: 5.0,
                decoder_ms: 6.0,
                start_ms: 7.0,
                stream_ms: 23.0,
                before_t0_ms: 620.0,
            })
        );
    }

    /// A missing breakdown stage is an error naming the stage (the run
    /// cannot be summarized without it).
    #[test]
    fn parse_fails_when_a_breakdown_stage_is_missing() {
        let child = json!({
            "stages": [
                {"name": "ff_connect_ms", "unit": "ms", "count": 1, "p50": 5.0},
            ]
        });
        let error = parse_first_frame_breakdown(&child).unwrap_err();
        assert!(
            error.contains("ff_decoder_ms"),
            "error names the missing stage: {error}"
        );
    }

    /// The two notes carry the per-stage medians over the runs, formatted
    /// exactly (connect + decoder + start + stream are the inside stages;
    /// before_t0 is outside first_frame_ms).
    #[test]
    fn breakdown_notes_report_the_medians() {
        let push_all = |values: &[f64]| {
            let mut s = Samples::new();
            for v in values {
                s.push(*v);
            }
            s
        };
        // 四个样本的中位数是线性插值（1, 2, 3, 10 → 2.5）。
        let connect = push_all(&[1.0, 2.0, 3.0, 10.0]);
        let decoder = push_all(&[6.0, 7.0]);
        let start = push_all(&[7.5]);
        let stream = push_all(&[23.0, 24.0, 25.0]);
        let before_t0 = push_all(&[600.0, 620.0, 640.0]);
        let notes = first_frame_breakdown_notes(&connect, &decoder, &start, &stream, &before_t0, 3);
        assert_eq!(notes.len(), 2, "exactly two breakdown notes");
        assert_eq!(
            notes[0],
            "first-frame breakdown (medians over 3 runs): connect 2.5 ms, \
             decoder 6.5 ms, start 7.5 ms, stream 24.0 ms"
        );
        assert_eq!(
            notes[1],
            "before t0, not in first_frame_ms: window rendered once (overlay \
             text included) and excluded from capture after 620.0 ms \
             (medians over 3 runs)"
        );
    }
}
