//! Shared `yq-cli` binary discovery and AI assistant `SKILL.md` generator /
//! installer used by both `yq-ffi` (`SettingsScreen > 常规`) and
//! `yq-cli skill install`.

use std::path::{Path, PathBuf};

/// Canonical skill directory name under each AI assistant's skills folder.
pub const YQDESK_SKILL_NAME: &str = "yqdesk-remote";

/// Three first-class AI coding assistant skill targets (`(display_label, relative_skill_md_path)`).
pub const AI_SKILL_TARGETS: [(&str, &[&str]); 3] = [
    (
        "Claude Code",
        &[".claude", "skills", YQDESK_SKILL_NAME, "SKILL.md"],
    ),
    (
        "Codex",
        &[".codex", "skills", YQDESK_SKILL_NAME, "SKILL.md"],
    ),
    (
        "Antigravity",
        &[".gemini", "config", "skills", YQDESK_SKILL_NAME, "SKILL.md"],
    ),
];

/// Inspection summary for local `yq-cli` binary and installed AI Skill files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiSkillProbe {
    pub cli_found: bool,
    pub cli_path: String,
    pub installed_targets: Vec<String>,
}

/// Resolves the current user's home directory (`USERPROFILE` on Windows, `HOME` elsewhere).
pub fn resolve_user_home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    } else {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

/// Resolves the absolute `SKILL.md` path for a target under `home_dir`.
pub fn skill_target_path(home_dir: &Path, rel_segments: &[&str]) -> PathBuf {
    let mut p = home_dir.to_path_buf();
    for seg in rel_segments {
        p.push(seg);
    }
    p
}

fn cli_binary_name() -> &'static str {
    if cfg!(windows) {
        "yq-cli.exe"
    } else {
        "yq-cli"
    }
}

/// Rejects symlinks and Windows NTFS reparse points (`FILE_ATTRIBUTE_REPARSE_POINT`).
pub fn ensure_skill_path_not_reparse(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(md) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                if md.file_type().is_symlink()
                    || (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                {
                    return Err(format!(
                        "拒绝写入符号链接或重解析点路径：{}",
                        path.display()
                    ));
                }
            }
            #[cfg(not(windows))]
            {
                if md.file_type().is_symlink() {
                    return Err(format!("拒绝写入符号链接路径：{}", path.display()));
                }
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("检查路径 {} 失败：{e}", path.display())),
    }
}

/// Searches for `yq-cli` (`yq-cli.exe` on Windows):
/// 1. Current executable itself if its file stem is `yq-cli`
/// 2. Sibling of `std::env::current_exe()`
/// 3. `<data_dir>/bin/yq-cli[.exe]` or `<data_dir>/yq-cli[.exe]` (when `data_dir` supplied)
/// 4. Workspace `target/{release,debug}/yq-cli[.exe]` ancestors of `current_exe()`
/// 5. System `PATH`
pub fn detect_yq_cli_binary(data_dir: Option<&Path>) -> Option<PathBuf> {
    let bin = cli_binary_name();

    if let Ok(exe) = std::env::current_exe() {
        if exe
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("yq-cli"))
            && exe.is_file()
        {
            return Some(exe);
        }
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin);
            if sibling.is_file() {
                return Some(sibling);
            }
            #[cfg(debug_assertions)]
            {
                let mut ancestor = Some(dir);
                for _ in 0..6 {
                    let Some(cur) = ancestor else { break };
                    for sub in [
                        cur.join("target").join("release").join(bin),
                        cur.join("target").join("debug").join(bin),
                    ] {
                        if sub.is_file() {
                            return Some(sub);
                        }
                    }
                    ancestor = cur.parent();
                }
            }
        }
    }

    if let Some(dir) = data_dir {
        for candidate in [dir.join("bin").join(bin), dir.join(bin)] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Inspects which of the three AI Skill targets (`Claude Code`, `Codex`,
/// `Antigravity`) already have a non-empty `SKILL.md` under `home_dir`.
pub fn inspect_installed_skills_in_home(home_dir: &Path) -> Vec<String> {
    let mut installed = Vec::with_capacity(AI_SKILL_TARGETS.len());
    for (label, rel) in AI_SKILL_TARGETS {
        let p = skill_target_path(home_dir, rel);
        if let Ok(md) = std::fs::symlink_metadata(&p)
            && md.is_file()
            && md.len() > 0
        {
            installed.push(label.to_owned());
        }
    }
    installed
}

/// Probes both `yq-cli` binary availability and installed `SKILL.md` targets.
pub fn probe_ai_skill_environment(
    home_dir: Option<&Path>,
    data_dir: Option<&Path>,
) -> AiSkillProbe {
    let cli = detect_yq_cli_binary(data_dir);
    let (cli_found, cli_path) = match cli {
        Some(p) => (true, p.to_string_lossy().into_owned()),
        None => (false, String::new()),
    };
    let installed_targets = home_dir
        .map(inspect_installed_skills_in_home)
        .unwrap_or_default();
    AiSkillProbe {
        cli_found,
        cli_path,
        installed_targets,
    }
}

/// Validates and formats `cli_path` for shell invocation inside `SKILL.md`.
/// Rejects control characters or shell/markdown metacharacters and safely
/// quotes paths containing whitespace.
fn format_cli_invocation(cli_path: Option<&str>) -> String {
    let Some(p) = cli_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return cli_binary_name().to_owned();
    };
    let unsafe_char = p.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '"' | '\'' | '`' | '$' | ';' | '|' | '&' | '<' | '>' | '\n' | '\r'
            )
    });
    if unsafe_char {
        return cli_binary_name().to_owned();
    }
    if p.chars().any(char::is_whitespace) {
        format!("\"{p}\"")
    } else {
        p.to_owned()
    }
}

/// Renders the complete `SKILL.md` document for Claude Code, Codex, and Antigravity.
pub fn render_yqdesk_skill_markdown(cli_path: Option<&str>) -> String {
    let cli = format_cli_invocation(cli_path);
    format!(
        r#"---
name: yqdesk-remote
description: Control, inspect, transfer files, run commands, take screenshots, and automate Windows GUI applications on remote YQdesk devices via yq-cli over end-to-end encrypted QUIC.
---

# YQdesk Remote Control & GUI Automation (`yq-cli`)

Use `{cli}` to inspect and operate remote machines registered under the user's YQdesk account, LAN discovery, 9-digit device ID, or connection ticket (`YQ1.*`). Every connection automatically pauses live video streaming (`SetVideoPaused(true)`) for near-zero bandwidth overhead.

## Executable Path
- CLI binary: `{cli}`

## Core Workflow Rules
1. **Discover targets first**: run `{cli} devices --json` (add `--lan` for local subnet scan) to list bound same-account devices, aliases, 9-digit IDs, and online state. Same-account trusted devices connect with zero password prompt; otherwise pass `--code <8-char>` or `--password <fixed-password>`.
2. **Prefer background (`--bg`) GUI automation**: when driving Windows GUI apps, inspect the control tree with `{cli} ui tree <target> --hwnd <HWND> --json`, then act with `--bg` (`invoke`, `set-value`, `click`, `type`, `key`, `scroll`) so you never hijack the remote user's physical mouse cursor or foreground window focus.
3. **Verify visually when needed**: capture a single window without disturbing focus via `{cli} shot <target> out.png --hwnd <HWND>`.

## Command Reference

### 1. Device Discovery & Network Diagnostics
```bash
{cli} devices --lan --json
{cli} doctor --json
```

### 2. Remote Command Execution & Interactive Shell
```bash
{cli} exec <target> "Get-Process | Select-Object -First 10" --timeout 30 --json
{cli} shell <target>
```
> Note: `exec` and `shell` require the remote machine to grant `CONTROL` permission and enable **允许远程终端** in **设置 › 安全**.

### 3. File & Recursive Folder Transfer (`YQDIR01`)
```bash
# Upload a local file or directory to remote receive directory
{cli} cp ./build-artifact <target>:

# Download a remote file or directory (absolute remote path) to local path
{cli} cp "<target>:C:\Logs\app" ./remote-logs
```

### 4. Window Enumeration & Targeted Screenshots
```bash
{cli} windows <target> --filter notepad --json
{cli} shot <target> screen.png
{cli} shot <target> window.png --hwnd 131942
{cli} shot <target> crop.png --region 0,0,1280,720
```

### 5. Windows UI Automation (`IUIAutomation`) Tree & Actions
```bash
# Read bounded control tree (depth <= 8, nodes <= 400)
{cli} ui tree <target> --hwnd <HWND> --depth 5 --json

# Trigger button / menu item via InvokePattern without moving cursor
{cli} ui invoke <target> --hwnd <HWND> --node 0.1.2 --bg --json
{cli} ui invoke <target> --hwnd <HWND> --name "确定" --bg --json

# Set input text via ValuePattern (with WM_SETTEXT fallback in --bg mode)
{cli} ui set-value <target> "hello world" --hwnd <HWND> --aid SearchBox --bg --json

# Click, type Unicode text, send key combos, or scroll
{cli} ui click <target> --hwnd <HWND> --xy 120,48 --bg --json
{cli} ui type <target> "Hello YQdesk" --hwnd <HWND> --node 0.2 --bg --json
{cli} ui key <target> "Ctrl+S" --hwnd <HWND> --bg --json
{cli} ui scroll <target> --hwnd <HWND> --dy -3 --bg --json
```
"#
    )
}

/// Writes `SKILL.md` into all three AI assistant skill directories under `home_dir`:
/// - `<HOME>/.claude/skills/yqdesk-remote/SKILL.md` (`Claude Code`)
/// - `<HOME>/.codex/skills/yqdesk-remote/SKILL.md` (`Codex`)
/// - `<HOME>/.gemini/config/skills/yqdesk-remote/SKILL.md` (`Antigravity`)
///
/// Returns the list of installed target display labels (`["Claude Code", "Codex", "Antigravity"]`)
/// and the written file paths.
pub fn install_ai_skills_to_home(
    home_dir: &Path,
    cli_path: Option<&str>,
) -> Result<(Vec<String>, Vec<PathBuf>), String> {
    if home_dir.as_os_str().is_empty() {
        return Err("无法定位用户主目录 (HOME / USERPROFILE)".to_owned());
    }
    ensure_skill_path_not_reparse(home_dir)?;

    let markdown = render_yqdesk_skill_markdown(cli_path);
    let mut labels = Vec::with_capacity(AI_SKILL_TARGETS.len());
    let mut written_paths = Vec::with_capacity(AI_SKILL_TARGETS.len());

    for (label, rel_segments) in AI_SKILL_TARGETS {
        let mut cur = home_dir.to_path_buf();
        for seg in &rel_segments[..rel_segments.len() - 1] {
            cur.push(seg);
            ensure_skill_path_not_reparse(&cur)?;
        }
        std::fs::create_dir_all(&cur)
            .map_err(|e| format!("创建 {label} Skill 目录 {} 失败：{e}", cur.display()))?;
        ensure_skill_path_not_reparse(&cur)?;

        let file_path = cur.join(rel_segments[rel_segments.len() - 1]);
        ensure_skill_path_not_reparse(&file_path)?;
        std::fs::write(&file_path, markdown.as_bytes())
            .map_err(|e| format!("写入 {label} Skill 文件 {} 失败：{e}", file_path.display()))?;

        labels.push(label.to_owned());
        written_paths.push(file_path);
    }

    Ok((labels, written_paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_ai_skills_writes_all_three_targets_into_temp_home() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_cli = r"C:\Program Files\YQdesk\yq-cli.exe";
        let (labels, paths) = install_ai_skills_to_home(tmp.path(), Some(fake_cli)).unwrap();

        assert_eq!(labels, vec!["Claude Code", "Codex", "Antigravity"]);
        assert_eq!(paths.len(), 3);
        assert_eq!(
            paths[0],
            tmp.path()
                .join(".claude")
                .join("skills")
                .join("yqdesk-remote")
                .join("SKILL.md")
        );
        assert_eq!(
            paths[1],
            tmp.path()
                .join(".codex")
                .join("skills")
                .join("yqdesk-remote")
                .join("SKILL.md")
        );
        assert_eq!(
            paths[2],
            tmp.path()
                .join(".gemini")
                .join("config")
                .join("skills")
                .join("yqdesk-remote")
                .join("SKILL.md")
        );

        for p in &paths {
            let content = std::fs::read_to_string(p).unwrap();
            assert!(content.contains("name: yqdesk-remote"));
            assert!(content.contains(&format!("\"{fake_cli}\"")));
            assert!(content.contains("ui invoke"));
        }

        assert_eq!(
            inspect_installed_skills_in_home(tmp.path()),
            vec!["Claude Code", "Codex", "Antigravity"]
        );
    }

    #[test]
    fn format_cli_invocation_rejects_shell_metacharacters_and_quotes_spaces() {
        assert_eq!(
            format_cli_invocation(Some(r"C:\Program Files\YQdesk\yq-cli.exe")),
            r#""C:\Program Files\YQdesk\yq-cli.exe""#
        );
        assert_eq!(
            format_cli_invocation(Some("/usr/local/bin/yq-cli")),
            "/usr/local/bin/yq-cli"
        );
        assert_eq!(
            format_cli_invocation(Some("yq-cli; rm -rf /")),
            cli_binary_name()
        );
        assert_eq!(
            format_cli_invocation(Some("C:\\bad`whoami`\\yq-cli.exe")),
            cli_binary_name()
        );
        assert_eq!(
            format_cli_invocation(Some("C:\\bad\"quote\\yq-cli.exe")),
            cli_binary_name()
        );
    }
}
