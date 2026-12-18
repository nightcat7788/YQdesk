//! Waits until the machine is quiet enough to measure: every 15 s it
//! samples `tasklist /FO CSV /NH`, and the machine counts as quiet only
//! after a clean 60-second stretch with none of the processes that could
//! disturb a run (build tools, the other lane binaries, foreign
//! `yq-bench.exe` instances — our own process is exempt).

use std::time::{Duration, Instant, SystemTime};

/// How often the process list is sampled.
const POLL_INTERVAL: Duration = Duration::from_secs(15);

/// The clean stretch a machine must show before it counts as quiet.
const QUIET_REQUIRED: Duration = Duration::from_secs(60);

/// What `wait_for_quiet_window` concluded.
pub enum QuietOutcome {
    /// The machine has been clean for the required stretch; `since` is the
    /// moment that clean run began.
    Quiet { since: SystemTime },
    /// `cap` elapsed before a clean stretch completed.
    TimedOut,
}

/// Polls the process list until the machine has been quiet for
/// [`QUIET_REQUIRED`], or gives up once `cap` has elapsed. The first poll
/// happens immediately, the rest every [`POLL_INTERVAL`].
pub fn wait_for_quiet_window(cap: Duration) -> QuietOutcome {
    let own_pid = std::process::id();
    let deadline = Instant::now() + cap;
    let mut clean_run_start: Option<Instant> = None;
    loop {
        let disturbed = match tasklist_output() {
            Ok(output) => has_disturbing_process(&output, own_pid),
            // 读不到进程列表时不能宣称安静。
            Err(_) => true,
        };
        if disturbed {
            clean_run_start = None;
        } else {
            match clean_run_start {
                Some(started) if started.elapsed() >= QUIET_REQUIRED => {
                    let since = SystemTime::now() - started.elapsed();
                    return QuietOutcome::Quiet { since };
                }
                Some(_) => {}
                None => clean_run_start = Some(Instant::now()),
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return QuietOutcome::TimedOut;
        }
        // 不睡过截止时刻：剩余时间不足一轮轮询间隔就只睡剩余时间。
        std::thread::sleep(POLL_INTERVAL.min(deadline - now));
    }
}

/// Runs one `tasklist /FO CSV /NH` sample.
fn tasklist_output() -> Result<String, String> {
    let output = std::process::Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .output()
        .map_err(|e| format!("running tasklist: {e}"))?;
    if !output.status.success() {
        return Err(format!("tasklist exited with {}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Parses one `tasklist /FO CSV /NH` sample and decides whether any
/// disturbing process is present. Pure function over the sample text so
/// tests never need to run `tasklist`.
fn has_disturbing_process(output: &str, own_pid: u32) -> bool {
    output.lines().any(|line| line_is_disturbing(line, own_pid))
}

/// One CSV row: `"name.exe","pid","Console","1","25,600 K"`.
fn line_is_disturbing(line: &str, own_pid: u32) -> bool {
    let Some((name, pid)) = parse_tasklist_row(line) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    if name == "yq-bench.exe" {
        // 除自己之外的 yq-bench.exe 才算打扰。
        return pid != own_pid;
    }
    name == "cargo.exe"
        || name == "rustc.exe"
        || name == "iroh-probe.exe"
        || name == "yq-app-desktop.exe"
        || (name.starts_with("media-loop") && name.ends_with(".exe"))
}

/// Splits one `tasklist /FO CSV /NH` row into its first two fields
/// (image name, PID). Numbers inside fields ("25,600 K") never break the
/// split because only the `","` field separator is matched.
fn parse_tasklist_row(line: &str) -> Option<(&str, u32)> {
    let inner = line.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut fields = inner.split("\",\"");
    let name = fields.next()?;
    let pid = fields.next()?.parse::<u32>().ok()?;
    Some((name, pid))
}

#[cfg(test)]
mod tests {
    use super::has_disturbing_process;

    /// A fixed `tasklist /FO CSV /NH` sample: one irrelevant row, one
    /// `cargo.exe` row, one `yq-bench.exe` row whose PID is this process.
    fn sample(cargo_row: bool) -> String {
        let own = std::process::id();
        let mut lines = String::from("\"chrome.exe\",\"999\",\"Console\",\"1\",\"51,032 K\"\r\n");
        if cargo_row {
            lines.push_str("\"cargo.exe\",\"1234\",\"Console\",\"1\",\"25,600 K\"\r\n");
        }
        lines.push_str(&format!(
            "\"yq-bench.exe\",\"{own}\",\"Console\",\"1\",\"10,200 K\"\r\n"
        ));
        lines
    }

    #[test]
    fn cargo_disturbs_and_own_yq_bench_does_not() {
        let own = std::process::id();
        assert!(
            has_disturbing_process(&sample(true), own),
            "有 cargo.exe 就不算安静"
        );
        assert!(
            !has_disturbing_process(&sample(false), own),
            "自己的 yq-bench.exe 不算打扰"
        );
        assert!(
            has_disturbing_process(&sample(false), own + 1),
            "别的 yq-bench.exe 实例算打扰"
        );
    }
}
