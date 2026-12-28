//! The `stream` scenario: one `_controlled` child and one `_controller`
//! child (both the same executable) run the full capture-to-render
//! pipeline over loopback; this side waits for them, reads the
//! controller's report, picks the stream stages out of it and writes the
//! final JSON.
//!
//! This module also carries the helpers both scenarios share: the bench
//! executable resolver (ruling R32), the child guard that never leaves a
//! process behind, bounded child waits, the quiet-window note, the
//! child-report JSON reassembly and the stdout table.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use yq_core::media::fec::FecMode;
use yq_core::media::send::AdaptMode;
use yq_core::stats::StageStat;

use crate::quiet_window::{QuietOutcome, wait_for_quiet_window};
use crate::report::{NETWORK_LABEL, Report, write_json};
use crate::unix_ms_now;
use crate::{Cc, ControlledArgs, ControllerArgs, ImpairedProfile, RateMode};

/// The quiet wait never runs longer than this (the plan's 45 minutes).
const QUIET_CAP: Duration = Duration::from_secs(45 * 60);

/// The `_controlled` child gets this much head start before the
/// `_controller` child is spawned (the plan's "多给 2 秒").
pub(crate) const CHILD_GRACE: Duration = Duration::from_secs(2);

/// The stages a final stream report carries, in the fixed order. The
/// controller child also writes `first_frame_ms` into its intermediate
/// report (the first-frame scenario reads it from there); the parent drops
/// it here so a stream report carries exactly these five.
const STREAM_STAGES: [&str; 5] = [
    "glass_to_glass_ms",
    "capture_to_recv_ms",
    "decode_ms",
    "render_ms",
    "frame_interval_ms",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Source {
    Scene,
    Desktop,
    /// A deterministic GPU-drawn source (`crates/yq-platform-windows`
    /// `SynthCapture`): the 4K path a machine without a 4K panel can still
    /// measure end to end (design section 8, 验证硬件的限制).
    Synth,
}

impl Source {
    /// The lowercase label used in CLI values, report notes and file names.
    pub fn as_label(self) -> &'static str {
        match self {
            Source::Scene => "scene",
            Source::Desktop => "desktop",
            Source::Synth => "synth",
        }
    }
}

/// How much entropy the synthetic source carries per frame (`--detail`;
/// only read by `--source synth`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Detail {
    /// Cheap content: a static background with one moving block - the
    /// cheap side a CBR padding budget is read against.
    Plain,
    /// Expensive content: a scrolled checkerboard plus fresh noise per
    /// frame - the content the 4K measurement runs on.
    Rich,
}

impl Detail {
    /// The lowercase label used in CLI values and the child command line.
    pub fn as_label(self) -> &'static str {
        match self {
            Detail::Plain => "plain",
            Detail::Rich => "rich",
        }
    }
}

/// Rich is the default: the synthetic source exists for the 4K
/// measurement, and that measurement runs on demanding content.
impl Default for Detail {
    fn default() -> Self {
        Detail::Rich
    }
}

/// Everything one `stream` run needs; `skip_quiet_window` exists only for
/// tests (the CLI never sets it — a report from a skipped quiet wait cannot
/// count as evidence). The weak-net fields (from `impaired` on) are read by
/// the in-process scenario only; with `impaired == none` (the default) the
/// run is today's two-process scenario, unchanged.
#[derive(Debug, Clone)]
pub struct StreamOpts {
    pub seconds: u64,
    pub width: u16,
    pub height: u16,
    pub bitrate_kbps: u32,
    pub source: Source,
    pub detail: Detail,
    pub impaired: ImpairedProfile,
    pub cc: Cc,
    pub fps_cap: u32,
    pub adapt: AdaptMode,
    pub fec: FecMode,
    pub intra_refresh: bool,
    pub rc: RateMode,
    pub seed: u64,
    pub no_window_exclusion: bool,
    pub out: PathBuf,
    pub check: bool,
    pub skip_quiet_window: bool,
}

/// Runs one `stream` measurement — or, with `no_window_exclusion`, a look
/// run that is never a measurement: waits for the quiet window unless
/// skipped, spawns the two child roles, waits for both under a hard cap,
/// reassembles the controller's report into the final stream report and
/// writes it to `opts.out`. No printing (the caller owns the table).
pub fn run_stream(opts: StreamOpts) -> Result<Report, String> {
    // 显示器亮着的整个场景才算数（见 `display` 模块）：等安静窗口之前就唤醒
    // 并保持，场景结束时放开——等窗口期间场景已经开始计时。
    let (_display, display_note) = crate::display::DisplayOn::keep_on();
    let load = load_note(opts.skip_quiet_window);
    let bench_exe = resolve_bench_exe()?;
    let work = WorkDirGuard::create()?;
    let ticket = work.path().join("ticket.txt");
    let child_report = work.path().join("controller-report.json");
    create_parent_dirs(&opts.out)?;

    let wait_cap = Duration::from_secs(opts.seconds + 60);
    let mut children = ChildGuard::default();

    children.spawn(
        controlled_command(
            &bench_exe,
            &ControlledArgs {
                ticket_file: ticket.clone(),
                seconds: opts.seconds,
                width: opts.width,
                height: opts.height,
                bitrate_kbps: Some(opts.bitrate_kbps),
                source: opts.source,
                detail: opts.detail,
                fps_cap: opts.fps_cap,
                runs: 1,
                click_pad: false,
                click_rect: None,
                click_log: None,
            },
        )?
        .env("YQ_BENCH_LOAD_NOTE", &load)
        .env("YQ_BENCH_DISPLAY_NOTE", &display_note)
        .env("YQ_BENCH_SOURCE", opts.source.as_label()),
    )?;
    std::thread::sleep(CHILD_GRACE);
    children.spawn(
        controller_command(
            &bench_exe,
            &ControllerArgs {
                ticket_file: ticket.clone(),
                seconds: opts.seconds,
                report: child_report.clone(),
                // 测量恒排除主控端窗口；只有 --no-window-exclusion 的看画面
                // 跑法（不是测量）把它放开。
                no_window_exclusion: opts.no_window_exclusion,
                click: None,
                click_target: None,
            },
        )?
        .env("YQ_BENCH_LOAD_NOTE", &load)
        .env("YQ_BENCH_DISPLAY_NOTE", &display_note)
        .env("YQ_BENCH_SOURCE", opts.source.as_label()),
    )?;

    // 上限 秒数 + 60 秒；超时或失败时 guard 的 Drop 会杀掉并收割两个孩子。
    // wait_taken 从末尾依次取走并等待：先主控端（最后生成的），后被控端，
    // 两边的退出状态都被读到（fix F——wait_last 会把主控端等两遍）。
    let status = children.wait_taken(wait_cap, "the controller child")?;
    ensure_success(status, "the controller child")?;
    let status = children.wait_taken(wait_cap, "the controlled child")?;
    ensure_success(status, "the controlled child")?;

    let text = std::fs::read_to_string(&child_report)
        .map_err(|e| format!("reading {}: {e}", child_report.display()))?;
    let child = parse_report_json(&text)?;
    // Nothing rendered means no measurement happened (review A1): a
    // frameless report must fail the run instead of landing where the
    // results document looks. `--check` semantics stay as they are.
    ensure_stage_measured(&child, "glass_to_glass_ms")?;
    let report = final_stream_report(&child, &opts)?;

    write_json(&opts.out, &report).map_err(|e| format!("writing {}: {e}", opts.out.display()))?;
    Ok(report)
}

/// Builds the final stream report from the controller child's
/// intermediate one: exactly the five stream stages, the child's notes and
/// environment, our title and the loopback network label.
fn final_stream_report(child: &Value, opts: &StreamOpts) -> Result<Report, String> {
    Ok(Report {
        title: format!(
            "stream {}x{} {} loopback {} s",
            opts.width,
            opts.height,
            opts.source.as_label(),
            opts.seconds,
        ),
        env: child.get("env").cloned().unwrap_or(Value::Null),
        network_label: NETWORK_LABEL.to_string(),
        stages: keep_stages(child, &STREAM_STAGES)?,
        notes: child_notes(child)?,
        // 流场景的子报告不带 extra 有效载荷（那是点击场景的）；最终报告
        // 整个省去这个字段，计划 A 的报告读起来不变。
        extra: None,
    })
}

/// The `load` note text, *without* the `load: ` prefix: the controller
/// child adds that single prefix when it writes the report (prefixing here
/// too is what produced `load: load: …`, review A2). `YQ_BENCH_LOAD_NOTE`
/// wins (it is also how the parent hands this text to the children);
/// otherwise the plan's three cases.
pub(crate) fn load_note(skip_quiet_window: bool) -> String {
    if let Ok(override_note) = std::env::var("YQ_BENCH_LOAD_NOTE") {
        return override_note;
    }
    if skip_quiet_window {
        return "quiet window skipped".to_string();
    }
    match wait_for_quiet_window(QUIET_CAP) {
        QuietOutcome::Quiet { since } => {
            format!("quiet window since unix_ms {}", unix_ms_of(since))
        }
        QuietOutcome::TimedOut => "measured under concurrent load".to_string(),
    }
}

fn unix_ms_of(t: SystemTime) -> u128 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Locates the bench executable to spawn the child roles from (ruling
/// R32): under `cargo test` `current_exe` is the test harness, not
/// `yq-bench.exe`, so when the current executable is not the bench itself
/// its ancestor directories (at most six levels) are searched for it.
pub(crate) fn resolve_bench_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    if is_bench_exe(&exe) {
        return Ok(exe);
    }
    let mut dir = exe.parent().map(Path::to_path_buf);
    for _ in 0..6 {
        let Some(current) = dir else { break };
        let candidate = current.join("yq-bench.exe");
        if candidate.is_file() {
            return Ok(candidate);
        }
        dir = current.parent().map(Path::to_path_buf);
    }
    Err(format!(
        "cannot locate yq-bench.exe: {} is not the bench binary and no ancestor \
         directory within six levels carries it (build the bin target first, \
         e.g. `cargo build -p yq-bench`)",
        exe.display(),
    ))
}

fn is_bench_exe(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("yq-bench.exe"))
}

/// A unique scratch directory under the system temp dir for tickets and
/// child reports. Its `Drop` removes it best-effort on every path — a run
/// that fails mid-way must not leave the ticket file behind (review
/// A-M7); success keeps its explicit error handling, failure simply
/// propagates and the guard cleans up on the way out.
pub(crate) struct WorkDirGuard {
    path: PathBuf,
}

impl WorkDirGuard {
    /// Creates the directory (it must exist before the children are
    /// spawned into it).
    pub(crate) fn create() -> Result<Self, String> {
        let path =
            std::env::temp_dir()
                .join(format!("yq-bench-{}-{}", std::process::id(), unix_ms_now(),));
        std::fs::create_dir_all(&path).map_err(|e| format!("creating {}: {e}", path.display()))?;
        Ok(Self { path })
    }

    /// The directory to put the ticket file and the child reports into.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for WorkDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(crate) fn create_parent_dirs(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    Ok(())
}

/// Builds the `_controlled` child command line (stdout/stderr inherited:
/// the child logs go to stderr, this process's stdout keeps the table).
pub(crate) fn controlled_command(
    bench_exe: &Path,
    args: &ControlledArgs,
) -> Result<Command, String> {
    // The parent always passes the bitrate explicitly; the source default
    // is only here so a hand-built args struct still produces a valid
    // command line (the same rule the child applies to its own args).
    let bitrate_kbps = args
        .bitrate_kbps
        .unwrap_or_else(|| crate::default_bitrate_kbps(args.source));
    let mut cmd = Command::new(bench_exe);
    cmd.args(["_controlled", "--ticket-file"])
        .arg(&args.ticket_file)
        .args(["--seconds", &args.seconds.to_string()])
        .args(["--width", &args.width.to_string()])
        .args(["--height", &args.height.to_string()])
        .args(["--bitrate-kbps", &bitrate_kbps.to_string()])
        .args(["--source", args.source.as_label()])
        .args(["--detail", args.detail.as_label()])
        .args(["--fps-cap", &args.fps_cap.to_string()])
        .args(["--runs", &args.runs.to_string()])
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    // 点击板的三个参数只在点击场景给出（Option 为 None 时不加参数）。
    if args.click_pad {
        cmd.arg("--click-pad");
    }
    if let Some(rect) = &args.click_rect {
        cmd.args(["--click-rect", rect]);
    }
    if let Some(log) = &args.click_log {
        cmd.args(["--click-log"]).arg(log);
    }
    Ok(cmd)
}

pub(crate) fn controller_command(
    bench_exe: &Path,
    args: &ControllerArgs,
) -> Result<Command, String> {
    let mut cmd = Command::new(bench_exe);
    cmd.args(["_controller", "--ticket-file"])
        .arg(&args.ticket_file)
        .args(["--seconds", &args.seconds.to_string()])
        .args(["--report"])
        .arg(&args.report)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if args.no_window_exclusion {
        cmd.arg("--no-window-exclusion");
    }
    // 点击的两个参数只在点击场景给出（Option 为 None 时不加参数）。
    if let Some(clicks) = args.click {
        cmd.args(["--click", &clicks.to_string()]);
    }
    if let Some(target) = &args.click_target {
        cmd.args(["--click-target", target]);
    }
    Ok(cmd)
}

/// Owns the spawned children and kills + reaps every one of them on Drop,
/// so no parent error path can leave a bench process (or its windows)
/// behind.
#[derive(Default)]
pub(crate) struct ChildGuard {
    children: Vec<Child>,
}

impl ChildGuard {
    /// Spawns `cmd` and adds the child to the guard.
    pub(crate) fn spawn(&mut self, cmd: &mut Command) -> Result<(), String> {
        let child = cmd
            .spawn()
            .map_err(|e| format!("spawning {}: {e}", cmd.get_program().to_string_lossy()))?;
        self.children.push(child);
        Ok(())
    }

    /// Bounded wait for the most recently spawned child: polls
    /// `try_wait` every 50 ms, errors once `cap` elapsed (the caller's
    /// guard still kills the siblings on the error path). The child
    /// stays in the guard — waiting it again re-waits the same one,
    /// which is what `first_frame`'s per-run waits rely on.
    pub(crate) fn wait_last(&mut self, cap: Duration, what: &str) -> Result<ExitStatus, String> {
        let index = self
            .children
            .len()
            .checked_sub(1)
            .ok_or_else(|| format!("{what}: no child was spawned"))?;
        wait_bounded(&mut self.children[index], cap, what)
    }

    /// Bounded wait for the first spawned child (index 0), the same poll
    /// loop as [`ChildGuard::wait_last`]. The child stays in the guard:
    /// `first_frame` spawns the controlled child first and a controller
    /// child per run after it, so its final wait must reach index 0 —
    /// `wait_last` would re-wait the last controller child, whose status
    /// the loop already took, and the controlled child's exit status
    /// would go unread (fix F).
    pub(crate) fn wait_first(&mut self, cap: Duration, what: &str) -> Result<ExitStatus, String> {
        let child = self
            .children
            .first_mut()
            .ok_or_else(|| format!("{what}: no child was spawned"))?;
        wait_bounded(child, cap, what)
    }

    /// Removes the most recently spawned child from the guard and waits
    /// for it under `cap`, so the next wait sees the one before it: the
    /// stream and click scenarios wait both of their children in order,
    /// and [`ChildGuard::wait_last`] — which never removes — would re-wait
    /// the last one twice and leave the other's exit status unread
    /// (reaped only by the `Drop`). On the error path the child goes
    /// back into the guard, whose `Drop` still kills and reaps it.
    pub(crate) fn wait_taken(&mut self, cap: Duration, what: &str) -> Result<ExitStatus, String> {
        let Some(mut child) = self.children.pop() else {
            return Err(format!("{what}: no child was spawned"));
        };
        match wait_bounded(&mut child, cap, what) {
            Ok(status) => Ok(status),
            // 回到 guard 里：Drop 的杀加收割不能因为这次等待失败而漏掉它。
            Err(e) => {
                self.children.push(child);
                Err(e)
            }
        }
    }
}

/// Bounded wait for one already-spawned child: polls `try_wait` every
/// 50 ms, errors once `cap` elapsed.
fn wait_bounded(child: &mut Child, cap: Duration, what: &str) -> Result<ExitStatus, String> {
    let deadline = Instant::now() + cap;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(e) => return Err(format!("{what}: try_wait: {e}")),
        }
        if Instant::now() >= deadline {
            return Err(format!("{what} did not exit within {cap:?}"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
        }
        for child in &mut self.children {
            let _ = child.wait();
        }
    }
}

pub(crate) fn ensure_success(status: ExitStatus, what: &str) -> Result<(), String> {
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{what} exited with {status}; its stderr carries the reason"
        ))
    }
}

/// Parses the controller child's intermediate report (a serialized
/// `Report`, which is `Serialize`-only, so the parent reads it as JSON and
/// rebuilds the types field by field).
pub(crate) fn parse_report_json(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("parsing the child report: {e}"))
}

pub(crate) fn child_notes(child: &Value) -> Result<Vec<String>, String> {
    let notes = child
        .get("notes")
        .and_then(Value::as_array)
        .ok_or("the child report has no notes array")?;
    notes
        .iter()
        .map(|note| {
            note.as_str()
                .map(str::to_owned)
                .ok_or("a note is not a string".to_string())
        })
        .collect()
}

/// The stages of the final report, in the order `keep` lists them; stages
/// the child did not produce are left out (an empty stage set is a
/// `--check` miss, not a crash).
pub(crate) fn keep_stages(child: &Value, keep: &[&str]) -> Result<Vec<StageStat>, String> {
    let stages = child
        .get("stages")
        .and_then(Value::as_array)
        .ok_or("the child report has no stages array")?;
    let mut out = Vec::new();
    for name in keep {
        if let Some(stage) = stages
            .iter()
            .find(|stage| stage.get("name").and_then(Value::as_str) == Some(*name))
        {
            out.push(stage_from_value(stage)?);
        }
    }
    Ok(out)
}

/// Fails the scenario when the child report does not carry `name`, or
/// carries it with `count == 0` (review A1): nothing rendered means no
/// measurement happened, and such a report must never be written out.
pub(crate) fn ensure_stage_measured(child: &Value, name: &str) -> Result<(), String> {
    let stages = child
        .get("stages")
        .and_then(Value::as_array)
        .ok_or("the child report has no stages array")?;
    let stage = stages
        .iter()
        .find(|stage| stage.get("name").and_then(Value::as_str) == Some(name))
        .ok_or_else(|| {
            format!("the child report has no {name} stage: nothing was rendered, no measurement happened")
        })?;
    let count = stage
        .get("count")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("the {name} stage has no count"))?;
    if count == 0 {
        return Err(format!(
            "the {name} stage has count 0: nothing was rendered, no measurement happened"
        ));
    }
    Ok(())
}

/// One stage's p50 value (first-frame aggregation reads the per-run
/// `first_frame_ms` this way).
pub(crate) fn stage_p50(child: &Value, name: &str) -> Result<f64, String> {
    let stages = child
        .get("stages")
        .and_then(Value::as_array)
        .ok_or("the child report has no stages array")?;
    let stage = stages
        .iter()
        .find(|stage| stage.get("name").and_then(Value::as_str) == Some(name))
        .ok_or_else(|| format!("the child report has no {name} stage"))?;
    stage
        .get("p50")
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("the {name} stage carries no p50"))
}

fn stage_from_value(value: &Value) -> Result<StageStat, String> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .ok_or("a stage has no name")?
        .to_string();
    let unit = value
        .get("unit")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the {name} stage has no unit"))?
        .to_string();
    let count = value
        .get("count")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("the {name} stage has no count"))?;
    let field = |key: &str| value.get(key).and_then(Value::as_f64);
    Ok(StageStat {
        name,
        unit,
        count: usize::try_from(count)
            .map_err(|e| format!("the stage count {count} does not fit usize: {e}"))?,
        p50: field("p50"),
        p95: field("p95"),
        p99: field("p99"),
        mean: field("mean"),
        max: field("max"),
    })
}

/// The measurement table the parent prints on stdout (stages in ms, then
/// the notes).
pub(crate) fn print_table(report: &Report) {
    println!("{}", report.title);
    println!(
        "{:<22}{:>8}{:>10}{:>10}{:>10}{:>10}{:>10}",
        "stage", "count", "p50", "p95", "p99", "mean", "max"
    );
    for stage in &report.stages {
        let cell = |v: Option<f64>| v.map_or_else(|| "-".to_string(), |v| format!("{v:.2}"));
        println!(
            "{:<22}{:>8}{:>10}{:>10}{:>10}{:>10}{:>10}",
            stage.name,
            stage.count,
            cell(stage.p50),
            cell(stage.p95),
            cell(stage.p99),
            cell(stage.mean),
            cell(stage.max),
        );
    }
    for note in &report.notes {
        println!("note: {note}");
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        ControlledArgs, ControllerArgs, Detail, Source, controlled_command, controller_command,
        ensure_stage_measured, resolve_bench_exe,
    };
    use serde_json::json;

    /// A frameless child report must fail the scenario (review A1): the
    /// measurement stage missing, or present with `count == 0`, both mean
    /// nothing rendered and no measurement happened.
    #[test]
    fn a_frameless_child_report_fails_the_run() {
        // No stages array at all.
        assert!(ensure_stage_measured(&json!({}), "glass_to_glass_ms").is_err());
        // The stage is absent (only an unrelated one exists).
        let child = json!({"stages": [{"name": "decode_ms", "unit": "ms", "count": 3}]});
        assert!(ensure_stage_measured(&child, "glass_to_glass_ms").is_err());
        // The stage exists with count == 0.
        let child = json!({"stages": [{"name": "glass_to_glass_ms", "unit": "ms", "count": 0}]});
        assert!(ensure_stage_measured(&child, "glass_to_glass_ms").is_err());
        // Measured: passes.
        let child = json!({"stages": [{"name": "glass_to_glass_ms", "unit": "ms", "count": 42}]});
        assert!(ensure_stage_measured(&child, "glass_to_glass_ms").is_ok());
    }

    /// Under `cargo test` the current executable is the test harness
    /// (`<target>/debug/build/yq-bench/<hash>/out/<name>-<hash>.exe`),
    /// exactly ruling R32's case: the resolver must walk up its ancestors
    /// to the bin target next to it. `cargo test` builds the bin target,
    /// so the resolved file exists.
    #[test]
    fn the_resolver_finds_the_bench_binary_from_the_test_harness() {
        let resolved = resolve_bench_exe().expect("the resolver should find yq-bench.exe");
        assert!(
            resolved
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("yq-bench.exe")),
            "resolved {} is not yq-bench.exe",
            resolved.display()
        );
        assert!(
            resolved.is_file(),
            "resolved {} is not a file",
            resolved.display()
        );
    }

    /// Waiting a guard that holds no child is a clean error, not a panic:
    /// `wait_last` and `wait_first` index the guard's list, `wait_taken`
    /// pops it — all three must refuse without a process. (The children
    /// order itself cannot be exercised in-process: it needs real spawned
    /// children, and the scenarios that spawn them are exactly the runs no
    /// test may start.)
    #[test]
    fn waiting_an_empty_guard_is_a_clean_error() {
        let mut guard = super::ChildGuard::default();
        assert!(guard.wait_last(std::time::Duration::ZERO, "x").is_err());
        assert!(guard.wait_taken(std::time::Duration::ZERO, "x").is_err());
        assert!(guard.wait_first(std::time::Duration::ZERO, "x").is_err());
    }

    /// The `_controlled` command line as plain strings, to assert on.
    fn controlled_command_line(args: &ControlledArgs) -> Vec<String> {
        controlled_command(Path::new("yq-bench.exe"), args)
            .expect("building the _controlled command never fails")
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    /// The value that follows `flag` on a command line built here.
    fn value_after<'a>(line: &'a [String], flag: &str) -> &'a str {
        let at = line
            .iter()
            .position(|arg| arg == flag)
            .unwrap_or_else(|| panic!("{flag} must be on the _controlled command line"));
        line.get(at + 1).map(String::as_str).unwrap_or_else(|| {
            panic!("{flag} must be followed by a value on the _controlled command line")
        })
    }

    /// `controlled_command` carries `--fps-cap` with the struct's value,
    /// always (the default included, like `--bitrate-kbps`): the
    /// two-process scenario must apply the parent's cap on the controlled
    /// side the way the in-process one does. Red until the flag reaches
    /// the child — the 2026-12-22 acceptance run measured `stream
    /// --fps-cap 30` presenting at 58 fps, no cap at all.
    #[test]
    fn the_controlled_command_line_carries_the_fps_cap() {
        let base = ControlledArgs {
            ticket_file: "ticket.txt".into(),
            seconds: 5,
            width: 1280,
            height: 720,
            bitrate_kbps: Some(4000),
            source: Source::Scene,
            detail: Detail::Rich,
            fps_cap: 30,
            runs: 1,
            click_pad: false,
            click_rect: None,
            click_log: None,
        };
        let capped = controlled_command_line(&base);
        assert_eq!(
            value_after(&capped, "--fps-cap"),
            "30",
            "--fps-cap must carry the struct's value"
        );
        // An uncapped struct still names the flag (0 = no cap), so a
        // hand-built args struct round-trips exactly like it does with
        // `--bitrate-kbps`.
        let uncapped = controlled_command_line(&ControlledArgs { fps_cap: 0, ..base });
        assert_eq!(value_after(&uncapped, "--fps-cap"), "0");
    }

    /// The first-frame scenario builds its `_controlled` args without a
    /// cap of its own (`FirstFrameOpts` carries no fps knob): the struct
    /// stays at 0 and its command line carries `--fps-cap 0`.
    #[test]
    fn the_first_frame_scenario_builds_uncapped_args() {
        let args = crate::first_frame::controlled_args(Path::new("ticket.txt"), 3);
        assert_eq!(args.fps_cap, 0, "first-frame has no cap of its own");
        assert_eq!(args.runs, 3, "the helper carries the run count");
        let line = controlled_command_line(&args);
        assert_eq!(value_after(&line, "--fps-cap"), "0");
    }

    /// The `_controller` command line as plain strings, to assert on.
    fn controller_command_line(args: &ControllerArgs) -> Vec<String> {
        controller_command(Path::new("yq-bench.exe"), args)
            .expect("building the _controller command never fails")
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    /// The `_controller` command line carries `--no-window-exclusion`
    /// exactly when the struct says so: the scenarios' default builds it
    /// false (the window excluded from the capture and cloaked, as every
    /// measurement needs), and only a look run asks for the window to
    /// show.
    #[test]
    fn the_controller_command_line_carries_the_window_exclusion_flag() {
        let base = ControllerArgs {
            ticket_file: "ticket.txt".into(),
            seconds: 5,
            report: "report.json".into(),
            no_window_exclusion: false,
            click: None,
            click_target: None,
        };
        let excluded = controller_command_line(&base);
        assert!(
            !excluded.contains(&"--no-window-exclusion".to_string()),
            "the default _controller line must not carry the flag: {excluded:?}"
        );
        let visible = controller_command_line(&ControllerArgs {
            no_window_exclusion: true,
            ..base
        });
        assert!(
            visible.contains(&"--no-window-exclusion".to_string()),
            "a flagged _controller line must carry the flag: {visible:?}"
        );
    }
}
