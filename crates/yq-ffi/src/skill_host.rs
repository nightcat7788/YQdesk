//! FFI host for AI Agent & CLI integration (`SettingsScreen > 常规` card):
//! - Probes local `yq-cli` executable availability and existing `SKILL.md`
//!   installations for `Claude Code`, `Codex`, and `Antigravity`.
//! - Handles `{"op": "ai_skill_refresh"}` and `{"op": "ai_skill_install"}`
//!   while preserving `aiSkill.lastAuditSummary`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use yq_core::skill::{
    AI_SKILL_TARGETS, AiSkillProbe, YQDESK_SKILL_NAME, detect_yq_cli_binary,
    inspect_installed_skills_in_home, install_ai_skills_to_home, probe_ai_skill_environment,
    render_yqdesk_skill_markdown, resolve_user_home_dir,
};

use crate::state::{AiSkillSnapshot, AppState};

static AI_SKILL_INSTALL_BUSY: AtomicBool = AtomicBool::new(false);

fn summarize_probe_status(probe: &AiSkillProbe) -> (String, String) {
    match (probe.cli_found, probe.installed_targets.is_empty()) {
        (true, false) => (
            format!(
                "yq-cli 已就绪，已同步至 {}",
                probe.installed_targets.join(" / ")
            ),
            "success".to_owned(),
        ),
        (true, true) => (
            "已检测到 yq-cli 组件，点击「一键安装 AI Skill」即可接入本地 AI 助手".to_owned(),
            "info".to_owned(),
        ),
        (false, false) => (
            format!(
                "AI Skill 已写入（{}），但当前目录或 PATH 中尚未检测到 yq-cli 可执行文件",
                probe.installed_targets.join(" / ")
            ),
            "warning".to_owned(),
        ),
        (false, true) => (
            "尚未检测到 yq-cli，请确认安装包完整或将 yq-cli 加入系统 PATH".to_owned(),
            "warning".to_owned(),
        ),
    }
}

/// Refreshes `state.ai_skill` using `home_dir` and `data_dir` without clearing
/// `last_audit_summary`.
pub fn refresh_ai_skill_state_with_home(
    state: &Arc<AppState>,
    home_dir: Option<&Path>,
    data_dir: Option<&Path>,
) -> AiSkillSnapshot {
    let probe = probe_ai_skill_environment(home_dir, data_dir);
    let (status_message, status_kind) = summarize_probe_status(&probe);

    state.update(|s| {
        s.ai_skill.cli_found = probe.cli_found;
        s.ai_skill.cli_path = probe.cli_path;
        s.ai_skill.installed_targets = probe.installed_targets;
        if !AI_SKILL_INSTALL_BUSY.load(Ordering::Acquire) {
            s.ai_skill.busy = false;
        }
        s.ai_skill.status_message = status_message;
        s.ai_skill.status_kind = status_kind;
    });
    state.lock().ai_skill.clone()
}

/// Refreshes `state.ai_skill` against the real user home directory and `data_dir`.
pub fn refresh_ai_skill_state(state: &Arc<AppState>, data_dir: &Path) -> AiSkillSnapshot {
    let home = resolve_user_home_dir();
    refresh_ai_skill_state_with_home(state, home.as_deref(), Some(data_dir))
}

/// Installs `SKILL.md` into Claude Code, Codex, and Antigravity skill folders
/// under `home_dir`, updating `state.ai_skill` atomically.
pub fn install_ai_skill_with_home(
    state: &Arc<AppState>,
    home_dir: Option<&Path>,
    data_dir: Option<&Path>,
    cli_override: Option<&str>,
) -> Result<String, String> {
    if AI_SKILL_INSTALL_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("正在同步 AI Skill 配置，请稍候".to_owned());
    }

    struct BusyGuard(Arc<AppState>);
    impl Drop for BusyGuard {
        fn drop(&mut self) {
            AI_SKILL_INSTALL_BUSY.store(false, Ordering::Release);
            self.0.update(|s| s.ai_skill.busy = false);
        }
    }
    let _guard = BusyGuard(Arc::clone(state));

    state.update(|s| {
        s.ai_skill.busy = true;
        s.ai_skill.status_message = "正在写入 Claude Code / Codex / Antigravity Skill…".to_owned();
        s.ai_skill.status_kind = "info".to_owned();
    });

    let Some(home) = home_dir else {
        let err = "未能识别当前用户主目录 (USERPROFILE / HOME)，无法写入 Skill".to_owned();
        state.update(|s| {
            s.ai_skill.status_message = err.clone();
            s.ai_skill.status_kind = "error".to_owned();
        });
        return Err(err);
    };

    let detected_cli = cli_override
        .map(str::to_owned)
        .or_else(|| detect_yq_cli_binary(data_dir).map(|p| p.to_string_lossy().into_owned()));
    let cli_found = detected_cli.is_some();
    let cli_path_str = detected_cli.clone().unwrap_or_default();

    match install_ai_skills_to_home(home, detected_cli.as_deref()) {
        Ok((targets, _paths)) => {
            let (msg, kind) = if cli_found {
                (
                    format!("已一键安装并同步 AI Skill 至 {}", targets.join("、")),
                    "success",
                )
            } else {
                (
                    format!(
                        "已写入 {} Skill 文件（请将 yq-cli 放入应用目录或 PATH 后使用）",
                        targets.join("、")
                    ),
                    "warning",
                )
            };
            state.update(|s| {
                s.ai_skill.cli_found = cli_found;
                s.ai_skill.cli_path = cli_path_str;
                s.ai_skill.installed_targets = targets;
                s.ai_skill.status_message = msg.clone();
                s.ai_skill.status_kind = kind.to_owned();
            });
            Ok(msg)
        }
        Err(err) => {
            state.update(|s| {
                s.ai_skill.cli_found = cli_found;
                s.ai_skill.cli_path = cli_path_str;
                s.ai_skill.status_message = err.clone();
                s.ai_skill.status_kind = "error".to_owned();
            });
            Err(err)
        }
    }
}

/// Entry point wired to `{"op": "ai_skill_install"}` in `runtime.rs`.
pub fn dispatch_ai_skill_install(state: &Arc<AppState>, data_dir: &Path) -> Result<String, String> {
    let home = resolve_user_home_dir();
    install_ai_skill_with_home(state, home.as_deref(), Some(data_dir), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_and_refresh_update_state_and_preserve_last_audit_summary() {
        let tmp = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());
        state.update(|s| {
            s.ai_skill.last_audit_summary = "12:00:00 · 来自 peer1 · list_windows (成功)".into();
        });

        let snap0 = refresh_ai_skill_state_with_home(&state, Some(tmp.path()), None);
        assert!(snap0.installed_targets.is_empty());
        assert_eq!(
            snap0.last_audit_summary,
            "12:00:00 · 来自 peer1 · list_windows (成功)"
        );

        let msg = install_ai_skill_with_home(
            &state,
            Some(tmp.path()),
            None,
            Some(r"C:\YQdesk\yq-cli.exe"),
        )
        .expect("install succeeds");
        assert!(msg.contains("Claude Code"));

        let snap1 = state.snapshot().ai_skill;
        assert!(snap1.cli_found);
        assert_eq!(snap1.cli_path, r"C:\YQdesk\yq-cli.exe");
        assert_eq!(
            snap1.installed_targets,
            vec!["Claude Code", "Codex", "Antigravity"]
        );
        assert!(!snap1.busy);
        assert_eq!(snap1.status_kind, "success");
        assert_eq!(
            snap1.last_audit_summary,
            "12:00:00 · 来自 peer1 · list_windows (成功)"
        );
    }
}
