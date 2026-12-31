//! Local settings commands only. Never accept a caller-supplied path,
//! layout, monitor ID or override for the controlled-session checks.
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::runtime::Handle;
use yq_platform_windows::virtual_display::{
    DISPLAY_RECOVERY_MAX_ATTEMPTS, DisplayRecoveryRecord, display_recovery_in_use,
    display_recovery_path, read_display_recovery_file,
};

use crate::state::AppState;

#[derive(Default)]
enum Attempt {
    #[default]
    Idle,
    Running(u32),
    Done(bool),
}

#[derive(Default)]
pub(super) struct Job(Mutex<Attempt>);

fn blocked(state: &AppState) -> Option<&'static str> {
    let snap = state.lock();
    if snap.being_controlled {
        Some("本机正在被远程控制，请在会话结束后重试")
    } else if snap.vdd.busy {
        Some("正在安装虚拟显示器驱动，请稍后重试")
    } else {
        None
    }
}

fn running(attempts: u32, accepted: bool) -> String {
    serde_json::json!({
        "ok": accepted, "supported":true, "pending":true, "busy":true,
        "canRetry":false, "paused":attempts >= DISPLAY_RECOVERY_MAX_ATTEMPTS,
        "failedAttempts":attempts, "restored":false, "message":"正在恢复本机显示布局"
    })
    .to_string()
}

impl Job {
    pub(super) fn busy(&self) -> bool {
        matches!(
            *self.0.lock().unwrap_or_else(PoisonError::into_inner),
            Attempt::Running(_)
        )
    }

    pub(super) fn dispatch<F>(
        self: &Arc<Self>,
        dir: &Path,
        state: &Arc<AppState>,
        retry: bool,
        runtime: &Handle,
        restore: F,
    ) -> String
    where
        F: FnOnce(&Path, &DisplayRecoveryRecord) -> bool + Send + 'static,
    {
        let mut attempt = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Attempt::Running(count) = *attempt {
            return running(count, !retry);
        }
        let exists = display_recovery_path(dir).try_exists().unwrap_or(true);
        let leased = exists && display_recovery_in_use(dir);
        let pending = exists && !leased;
        let record = pending.then(|| read_display_recovery_file(dir)).flatten();
        let attempts = record.as_ref().map_or(0, |r| r.failed_attempts);
        let paused = attempts >= DISPLAY_RECOVERY_MAX_ATTEMPTS;
        let restored = !exists && !retry && matches!(*attempt, Attempt::Done(true));
        let disabled = if leased {
            Some("本机显示布局正在使用，请在虚拟屏会话结束后重试")
        } else if !pending {
            Some(if restored {
                "已回读确认原始显示布局"
            } else {
                "没有待恢复的显示布局"
            })
        } else if record.is_none() {
            Some("显示布局记录损坏或不可读，已保留原文件，请在 Windows 显示设置中核对布局")
        } else {
            blocked(state)
        };
        if retry
            && disabled.is_none()
            && let Some(record) = record
        {
            let job = Arc::clone(self);
            let state = Arc::clone(state);
            let dir = dir.to_owned();
            *attempt = Attempt::Running(attempts);
            runtime.spawn_blocking(move || {
                // Recheck the session after scheduling. The platform also
                // rechecks the exact snapshot under its exclusive lease.
                let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    blocked(&state).is_none() && restore(&dir, &record)
                }))
                .unwrap_or(false);
                *job.0.lock().unwrap_or_else(PoisonError::into_inner) = Attempt::Done(ok);
            });
            return running(attempts, true);
        }

        let message = disabled.unwrap_or_else(|| {
            if matches!(*attempt, Attempt::Done(false)) {
                "显示布局尚未恢复，请确认原显示器已连接且布局未被手动更改"
            } else if paused {
                "已暂停自动恢复，请确认原显示器已连接后手动重试"
            } else {
                "上次虚拟屏会话的显示布局尚未恢复，请确认原显示器已连接"
            }
        });
        serde_json::json!({
            "ok":!retry, "supported":true, "pending":pending, "busy":false,
            "canRetry":disabled.is_none(), "paused":paused, "failedAttempts":attempts,
            "restored":restored, "message":message
        })
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use yq_platform_windows::virtual_display::{FakeVddBackend, VirtualDisplayController};

    fn inspect(job: &Arc<Job>, dir: &Path, state: &Arc<AppState>, retry: bool) -> Value {
        serde_json::from_str(
            &job.dispatch(dir, state, retry, &Handle::current(), |_, _| {
                panic!("status and denied retries must not call a display backend")
            }),
        )
        .unwrap()
    }

    fn write_pending(dir: &Path) {
        std::fs::write(
            display_recovery_path(dir),
            r#"{"vddMountedBySession":true,"backend":"MttVDD","displays":[],"failedAttempts":5}"#,
        )
        .unwrap();
    }

    #[tokio::test]
    async fn display_recovery_denies_absent_invalid_active_or_busy_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let state = Arc::new(AppState::default());
        let job = Arc::new(Job::default());
        let missing = inspect(&job, path, &state, true);
        assert_eq!(missing["pending"], false);
        assert_eq!(missing["ok"], false);
        assert!(std::fs::read_dir(path).unwrap().next().is_none());

        let (fake, _) = FakeVddBackend::headless(true, None);
        let controller = VirtualDisplayController::with_backend(
            path.to_owned(),
            Box::new(fake),
            0,
            (1920, 1080),
        );
        controller.ensure_headless_fallback().unwrap().unwrap();
        let active = inspect(&job, path, &state, true);
        assert_eq!(active["ok"], false);
        assert_eq!(active["pending"], false);
        assert_eq!(active["canRetry"], false);
        drop(controller);
        std::fs::write(display_recovery_path(path), b"{bad").unwrap();
        let invalid = inspect(&job, path, &state, true);
        assert_eq!(invalid["ok"], false);
        assert_eq!(invalid["pending"], true);
        assert_eq!(invalid["canRetry"], false);
        assert_eq!(std::fs::read(display_recovery_path(path)).unwrap(), b"{bad");
        write_pending(path);
        state.update(|s| s.being_controlled = true);
        assert_eq!(inspect(&job, path, &state, true)["ok"], false);
        state.update(|s| {
            s.being_controlled = false;
            s.vdd.busy = true;
        });
        assert_eq!(inspect(&job, path, &state, true)["ok"], false);
        assert!(!job.busy());
    }

    #[tokio::test]
    async fn display_recovery_retries_are_single_flight_and_report_the_worker_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let state = Arc::new(AppState::default());
        let job = Arc::new(Job::default());
        write_pending(path);
        let before = inspect(&job, path, &state, false);
        assert_eq!(before["paused"], true);
        assert_eq!(before["failedAttempts"], 5);
        assert_eq!(before["canRetry"], true);
        assert!(!before.to_string().contains("MttVDD"));

        let runs = Arc::new(AtomicUsize::new(0));
        for success in [false, true] {
            let (release, hold) = std::sync::mpsc::channel();
            let count = Arc::clone(&runs);
            let started: Value = serde_json::from_str(&job.dispatch(
                path,
                &state,
                true,
                &Handle::current(),
                move |dir, record| {
                    count.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(record.failed_attempts, 5);
                    hold.recv_timeout(Duration::from_secs(3)).unwrap();
                    if success {
                        std::fs::remove_file(display_recovery_path(dir)).unwrap();
                    }
                    success
                },
            ))
            .unwrap();
            assert_eq!(started["ok"], true);
            assert_eq!(started["busy"], true);
            assert_eq!(inspect(&job, path, &state, true)["ok"], false);
            assert_eq!(inspect(&job, path, &state, false)["busy"], true);
            release.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                while job.busy() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let end = inspect(&job, path, &state, false);
            assert_eq!(end["restored"], success);
            assert_eq!(end["pending"], !success);
            assert_eq!(end["canRetry"], !success);
        }
        assert_eq!(runs.load(Ordering::Relaxed), 2);
    }
}
