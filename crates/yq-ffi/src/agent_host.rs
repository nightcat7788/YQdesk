//! Controlled-side `FEATURE_AGENT_CONTROL` request dispatcher, security gates,
//! `CreateProcessAsUserW` service de-escalation, and 5 MiB rotating JSONL audit
//! engine (`<data_dir>/agent_audit.log`).

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use yq_core::protocol::{
    AGENT_EXEC_DEFAULT_TIMEOUT_SECS, AGENT_EXEC_MAX_OUTPUT_BYTES, AGENT_EXEC_MAX_TIMEOUT_SECS,
    AGENT_EXEC_MIN_TIMEOUT_SECS, AgentOp, AgentResponse, ExecResponse, UiActionKind,
    chunk_agent_payload, encode_agent_response, permission, truncate_utf8_on_char_boundary,
};
use yq_core::settings::SettingsStore;
use yq_core::transport::controlled::ControlledSession;

use crate::service_host::{program_data_root, service_gnb_dir, service_private_dir};
#[cfg(any(not(windows), test))]
use crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG;
use crate::service_ipc::{
    SERVICE_PRIVATE_PATH_REFUSAL_MSG, ServiceAgentContext, ensure_not_reparse_point,
    is_path_blocked_against_private,
};
use crate::state::{AppState, short_id, unix_ms_now};
use crate::terminal_host::kill_process_tree;

/// Maximum size of `<data_dir>/agent_audit.log` before rotating to `.1` (`5 MiB`).
pub const AGENT_AUDIT_MAX_BYTES: u64 = 5 * 1024 * 1024;

pub const AGENT_REFUSE_READ_ONLY: &str = "只读会话无权执行 AI Agent 操控指令";
pub const AGENT_REFUSE_TERMINAL_OFF: &str =
    "被控端未开启远程终端权限，请在「设置 › 安全」开启允许远程终端";

static AUDIT_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuditRecord<'a> {
    ts_unix_ms: u64,
    peer: &'a str,
    request_id: u64,
    op: &'a str,
    detail: String,
    ok: bool,
    #[serde(skip_serializing_if = "str::is_empty")]
    error: &'a str,
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

/// Redacts secrets (`--password`, `--code`, `token=`, `secret=`, typed values)
/// from command/action strings before writing audit summaries or JSONL logs.
pub fn redact_op_detail(op: &AgentOp) -> String {
    match op {
        AgentOp::Exec { command, .. } => redact_command_preview(command),
        AgentOp::ListWindows { filter } => match filter.as_deref() {
            Some(f) if !f.trim().is_empty() => {
                format!("filter={}", sanitize_single_line(f, 48))
            }
            _ => "all".to_owned(),
        },
        AgentOp::Screenshot { target } => format!("{target:?}"),
        AgentOp::UiTree { hwnd, max_depth } => format!("hwnd={hwnd} depth={max_depth}"),
        AgentOp::UiAction(req) => {
            let extra = match &req.kind {
                UiActionKind::SetValue { value } => {
                    format!(" value=<redacted:{}chars>", value.chars().count())
                }
                UiActionKind::TypeText { text } => {
                    format!(" text=<redacted:{}chars>", text.chars().count())
                }
                UiActionKind::Key { key } => format!(" key={}", sanitize_single_line(key, 32)),
                _ => String::new(),
            };
            format!(
                "kind={} hwnd={} bg={}{extra}",
                req.kind.kind_name(),
                req.hwnd,
                req.background
            )
        }
    }
}

fn redact_command_preview(cmd: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut redact_next = false;
    for raw_tok in cmd.split_whitespace() {
        if redact_next {
            tokens.push("<redacted>".to_owned());
            redact_next = false;
            continue;
        }
        let lower = raw_tok.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "--password" | "--code" | "-p" | "--token" | "--secret" | "--api-key"
        ) {
            tokens.push(raw_tok.to_owned());
            redact_next = true;
            continue;
        }
        if let Some((k, _)) = raw_tok.split_once('=') {
            let kl = k.trim_start_matches('-').to_ascii_lowercase();
            if kl.contains("password")
                || kl.contains("secret")
                || kl.contains("token")
                || kl == "code"
                || kl.contains("apikey")
            {
                tokens.push(format!("{k}=<redacted>"));
                continue;
            }
        }
        tokens.push(raw_tok.to_owned());
    }
    sanitize_single_line(&tokens.join(" "), 120)
}

fn format_hms_utc(unix_ms: u64) -> String {
    let secs = (unix_ms / 1000) % 86_400;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Appends one sanitized JSONL line to `<data_dir>/agent_audit.log` (rotating to
/// `agent_audit.log.1` when size exceeds `5 MiB`) and returns the UI summary string.
pub fn record_agent_audit(
    data_dir: &Path,
    state: Option<&Arc<AppState>>,
    peer_label: &str,
    request_id: u64,
    op: &AgentOp,
    outcome: &Result<(), &str>,
) -> String {
    let now_ms = unix_ms_now();
    let op_name = op.op_name();
    let detail = redact_op_detail(op);
    let (ok, err_str) = match outcome {
        Ok(()) => (true, ""),
        Err(e) => (false, *e),
    };

    let summary = if ok {
        format!(
            "{} · 来自 {} · {} ({})",
            format_hms_utc(now_ms),
            sanitize_single_line(peer_label, 24),
            op_name,
            sanitize_single_line(&detail, 48)
        )
    } else {
        format!(
            "{} · 来自 {} · {} 已拦截 ({})",
            format_hms_utc(now_ms),
            sanitize_single_line(peer_label, 24),
            op_name,
            sanitize_single_line(err_str, 48)
        )
    };

    if let Some(st) = state {
        let sum_clone = summary.clone();
        st.update(|s| {
            s.ai_skill.last_audit_summary = sum_clone;
        });
    }

    let rec = AuditRecord {
        ts_unix_ms: now_ms,
        peer: peer_label,
        request_id,
        op: op_name,
        detail,
        ok,
        error: &sanitize_single_line(err_str, 160),
    };
    if let Ok(mut line) = serde_json::to_vec(&rec) {
        line.push(b'\n');
        let _ = write_audit_line_rotating(data_dir, &line);
    }

    summary
}

fn write_audit_line_rotating(data_dir: &Path, line: &[u8]) -> Result<(), String> {
    let _guard = AUDIT_WRITE_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let _ = std::fs::create_dir_all(data_dir);
    let log_path = data_dir.join("agent_audit.log");
    let rotated_path = data_dir.join("agent_audit.log.1");
    ensure_not_reparse_point(&log_path)?;
    ensure_not_reparse_point(&rotated_path)?;

    let current_len = std::fs::symlink_metadata(&log_path)
        .map(|m| m.len())
        .unwrap_or(0);
    if current_len > 0 && current_len.saturating_add(line.len() as u64) > AGENT_AUDIT_MAX_BYTES {
        let _ = std::fs::remove_file(&rotated_path);
        let _ = std::fs::rename(&log_path, &rotated_path);
    }

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("打开审计日志失败：{e}"))?;
    file.write_all(line)
        .map_err(|e| format!("写入审计日志失败：{e}"))?;
    Ok(())
}

/// Checks that neither `cwd` nor any path reference inside `command` targets
/// `%ProgramData%\YQdesk\private` or `%ProgramData%\YQdesk\gnb` (or
/// `extra_private_dir` and its sibling `gnb` directory).
pub fn check_exec_paths_allowed(
    command: &str,
    cwd: Option<&str>,
    extra_private_dir: Option<&Path>,
) -> Result<(), String> {
    let default_root = program_data_root();
    let default_private = service_private_dir(&default_root);
    let default_gnb = service_gnb_dir(&default_root);
    let mut protected_dirs: Vec<PathBuf> = vec![default_private, default_gnb];
    if let Some(extra) = extra_private_dir
        && !extra.as_os_str().is_empty()
    {
        protected_dirs.push(extra.to_path_buf());
        if let Some(parent) = extra.parent() {
            protected_dirs.push(service_gnb_dir(parent));
        }
    }

    if let Some(cwd_raw) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        let cwd_path = Path::new(cwd_raw);
        for prot in &protected_dirs {
            if is_path_blocked_against_private(cwd_path, prot, false) {
                return Err(SERVICE_PRIVATE_PATH_REFUSAL_MSG.to_owned());
            }
        }
    }

    // Normalize slashes and collapse consecutive slashes to catch env-var and literal forms.
    let mut collapsed = String::with_capacity(command.len());
    let mut prev_slash = false;
    for ch in command.chars() {
        let c = if ch == '\\' {
            '/'
        } else {
            ch.to_ascii_lowercase()
        };
        if c == '/' {
            if !prev_slash {
                collapsed.push('/');
            }
            prev_slash = true;
        } else {
            prev_slash = false;
            collapsed.push(c);
        }
    }

    for marker in [
        "programdata/yqdesk/private",
        "%programdata%/yqdesk/private",
        "$env:programdata/yqdesk/private",
        "${env:programdata}/yqdesk/private",
        "allusersprofile/yqdesk/private",
        "%allusersprofile%/yqdesk/private",
        "$env:allusersprofile/yqdesk/private",
        "${env:allusersprofile}/yqdesk/private",
        "programdata/yqdesk/gnb",
        "%programdata%/yqdesk/gnb",
        "$env:programdata/yqdesk/gnb",
        "${env:programdata}/yqdesk/gnb",
        "allusersprofile/yqdesk/gnb",
        "%allusersprofile%/yqdesk/gnb",
        "$env:allusersprofile/yqdesk/gnb",
        "${env:allusersprofile}/yqdesk/gnb",
    ] {
        if collapsed.contains(marker) {
            return Err(SERVICE_PRIVATE_PATH_REFUSAL_MSG.to_owned());
        }
    }

    for prot in &protected_dirs {
        let norm_prot = prot
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        if !norm_prot.is_empty() && collapsed.contains(&norm_prot) {
            return Err(SERVICE_PRIVATE_PATH_REFUSAL_MSG.to_owned());
        }
    }

    // Also inspect individual quoted/unquoted tokens as candidate filesystem paths.
    for raw_tok in command.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '|'))
    {
        let tok = raw_tok.trim();
        if tok.is_empty() {
            continue;
        }
        if tok.contains('\\') || tok.contains('/') || tok.contains(':') {
            let candidate = match cwd.map(str::trim).filter(|s| !s.is_empty()) {
                Some(base) if !Path::new(tok).is_absolute() => Path::new(base).join(tok),
                _ => PathBuf::from(tok),
            };
            for prot in &protected_dirs {
                if is_path_blocked_against_private(&candidate, prot, false) {
                    return Err(SERVICE_PRIVATE_PATH_REFUSAL_MSG.to_owned());
                }
            }
        }
    }

    Ok(())
}

fn clamp_exec_timeout_secs(raw: u32) -> u32 {
    if raw == 0 {
        AGENT_EXEC_DEFAULT_TIMEOUT_SECS
    } else {
        raw.clamp(AGENT_EXEC_MIN_TIMEOUT_SECS, AGENT_EXEC_MAX_TIMEOUT_SECS)
    }
}

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
    max_bytes: usize,
) -> std::thread::JoinHandle<(String, bool)> {
    std::thread::spawn(move || {
        let mut collected: Vec<u8> = Vec::new();
        let mut overflow = false;
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let remaining = max_bytes.saturating_sub(collected.len());
                    if remaining > 0 {
                        let take = n.min(remaining);
                        collected.extend_from_slice(&buf[..take]);
                        if take < n {
                            overflow = true;
                        }
                    } else {
                        overflow = true;
                    }
                }
            }
        }
        let lossy = String::from_utf8_lossy(&collected);
        let (cut, was_cut) = truncate_utf8_on_char_boundary(&lossy, max_bytes);
        (cut, overflow || was_cut)
    })
}

fn execute_command_blocking(
    command: &str,
    timeout_secs: u32,
    cwd: Option<&str>,
    service_ctx: Option<&ServiceAgentContext>,
) -> Result<ExecResponse, String> {
    if command.trim().is_empty() {
        return Err("执行命令不能为空".to_owned());
    }
    let timeout = Duration::from_secs(u64::from(clamp_exec_timeout_secs(timeout_secs)));
    let cwd_path = cwd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let started = Instant::now();

    if let Some(svc_ctx) = service_ctx {
        // Mandatory Windows SYSTEM service mode invariant:
        // 1. Verify unlocked interactive desktop + logged-in user token.
        // 2. Spawn strictly via `CreateProcessAsUserW` — NEVER fall back to SYSTEM!
        let _profile = svc_ctx.resolve_logged_in_user_profile()?;
        #[cfg(test)]
        if svc_ctx.has_fake_probe() {
            return Err("测试探针模式禁止直接派生真实服务子进程".to_owned());
        }
        #[cfg(windows)]
        {
            let spawned = yq_platform_windows::sysinfo::spawn_command_as_console_user(
                svc_ctx.console_session_id,
                command,
                cwd_path.as_deref(),
            )?;
            let out_join = spawn_bounded_reader(spawned.stdout, AGENT_EXEC_MAX_OUTPUT_BYTES);
            let err_join = spawn_bounded_reader(spawned.stderr, AGENT_EXEC_MAX_OUTPUT_BYTES);
            let mut timed_out = false;
            let exit_code = loop {
                if let Some(code) = spawned.process.try_wait()? {
                    break code;
                }
                if started.elapsed() >= timeout {
                    timed_out = true;
                    kill_process_tree(spawned.process.pid);
                    spawned.process.kill_and_wait();
                    break -1;
                }
                std::thread::sleep(Duration::from_millis(25));
            };
            let (stdout, out_trunc) = out_join.join().unwrap_or_default();
            let (stderr, err_trunc) = err_join.join().unwrap_or_default();
            return Ok(ExecResponse {
                exit_code,
                stdout,
                stderr,
                timed_out,
                truncated: out_trunc || err_trunc,
                duration_ms: started.elapsed().as_millis() as u64,
            });
        }
        #[cfg(not(windows))]
        {
            let _ = cwd_path;
            return Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned());
        }
    }

    // Normal interactive user session (non-SYSTEM).
    let mut cmd = build_normal_user_command(command);
    if let Some(ref dir) = cwd_path {
        if !dir.is_dir() {
            return Err(format!("指定的工作目录不存在：{}", dir.display()));
        }
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动命令子进程失败：{e}"))?;
    let pid = child.id();
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "无法捕获子进程 stdout".to_owned())?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| "无法捕获子进程 stderr".to_owned())?;

    let out_join = spawn_bounded_reader(stdout_pipe, AGENT_EXEC_MAX_OUTPUT_BYTES);
    let err_join = spawn_bounded_reader(stderr_pipe, AGENT_EXEC_MAX_OUTPUT_BYTES);

    let mut timed_out = false;
    let exit_code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(-1),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    timed_out = true;
                    kill_process_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    break -1;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("等待子进程状态失败：{e}")),
        }
    };

    let (stdout, out_trunc) = out_join.join().unwrap_or_default();
    let (stderr, err_trunc) = err_join.join().unwrap_or_default();
    Ok(ExecResponse {
        exit_code,
        stdout,
        stderr,
        timed_out,
        truncated: out_trunc || err_trunc,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

fn build_normal_user_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = format!(
            "$utf8=[System.Text.UTF8Encoding]::new($false); \
             try {{ [Console]::OutputEncoding=$utf8 }} catch {{}}; \
             $OutputEncoding=$utf8; \
             {command}"
        );
        let mut c = Command::new("powershell.exe");
        c.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    }
}

/// Validates all security gates and executes one [`AgentOp`].
pub async fn evaluate_agent_request(
    data_dir: &Path,
    granted: u8,
    service_ctx: Option<ServiceAgentContext>,
    op: AgentOp,
) -> Result<AgentResponse, String> {
    // 1. View-only sessions (including 15-min web share viewers) are 100% blocked.
    if granted != permission::CONTROL {
        return Err(AGENT_REFUSE_READ_ONLY.to_owned());
    }

    // 2. In Windows SYSTEM service mode, Winlogon lock screen or missing logged-in
    //    interactive user token 100% blocks EVERY AgentOp without exception.
    if let Some(ref svc) = service_ctx {
        svc.resolve_logged_in_user_profile()?;
    }

    match op {
        AgentOp::Exec {
            command,
            timeout_secs,
            cwd,
        } => {
            let allow_terminal = SettingsStore::open(data_dir)
                .and_then(|s| s.load())
                .map(|f| f.allow_terminal)
                .unwrap_or(true);
            if !allow_terminal {
                return Err(AGENT_REFUSE_TERMINAL_OFF.to_owned());
            }
            let extra_priv = service_ctx.as_ref().map(|c| c.private_dir.as_path());
            check_exec_paths_allowed(&command, cwd.as_deref(), extra_priv)?;

            tokio::task::spawn_blocking(move || {
                execute_command_blocking(
                    &command,
                    timeout_secs,
                    cwd.as_deref(),
                    service_ctx.as_ref(),
                )
                .map(AgentResponse::Exec)
            })
            .await
            .map_err(|e| format!("命令执行任务异常：{e}"))?
        }
        AgentOp::ListWindows { filter } => {
            #[cfg(windows)]
            {
                tokio::task::spawn_blocking(move || {
                    yq_platform_windows::ui_automation::list_top_windows(filter.as_deref())
                        .map(AgentResponse::ListWindows)
                        .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| format!("枚举窗口任务异常：{e}"))?
            }
            #[cfg(not(windows))]
            {
                let _ = filter;
                Err("当前被控端平台暂不支持窗口枚举".to_owned())
            }
        }
        AgentOp::Screenshot { target } => {
            #[cfg(windows)]
            {
                tokio::task::spawn_blocking(move || {
                    yq_platform_windows::ui_automation::capture_screenshot(&target)
                        .map(AgentResponse::Screenshot)
                        .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| format!("截屏任务异常：{e}"))?
            }
            #[cfg(not(windows))]
            {
                let _ = target;
                Err("当前被控端平台暂不支持桌面抓图".to_owned())
            }
        }
        AgentOp::UiTree { hwnd, max_depth } => {
            #[cfg(windows)]
            {
                let impersonate_session_id = service_ctx.as_ref().and_then(|svc_ctx| {
                    let use_impersonation = {
                        #[cfg(test)]
                        {
                            !svc_ctx.has_fake_probe()
                        }
                        #[cfg(not(test))]
                        {
                            true
                        }
                    };
                    use_impersonation.then_some(svc_ctx.console_session_id)
                });
                tokio::task::spawn_blocking(move || {
                    yq_platform_windows::ui_automation::inspect_ui_tree_with_impersonation(
                        hwnd,
                        max_depth,
                        impersonate_session_id,
                    )
                    .map(AgentResponse::UiTree)
                    .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| format!("读取 UI 控件树任务异常：{e}"))?
            }
            #[cfg(not(windows))]
            {
                let _ = (hwnd, max_depth);
                Err("当前被控端平台暂不支持 Windows UI Automation".to_owned())
            }
        }
        AgentOp::UiAction(req) => {
            let allow_terminal = SettingsStore::open(data_dir)
                .and_then(|s| s.load())
                .map(|f| f.allow_terminal)
                .unwrap_or(true);
            if !allow_terminal {
                return Err(AGENT_REFUSE_TERMINAL_OFF.to_owned());
            }
            #[cfg(windows)]
            {
                let impersonate_session_id = service_ctx.as_ref().and_then(|svc_ctx| {
                    let use_impersonation = {
                        #[cfg(test)]
                        {
                            !svc_ctx.has_fake_probe()
                        }
                        #[cfg(not(test))]
                        {
                            true
                        }
                    };
                    use_impersonation.then_some(svc_ctx.console_session_id)
                });
                tokio::task::spawn_blocking(move || {
                    yq_platform_windows::ui_automation::perform_ui_action_with_impersonation(
                        &req,
                        impersonate_session_id,
                    )
                    .map(AgentResponse::UiAction)
                    .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| format!("执行 UI 动作任务异常：{e}"))?
            }
            #[cfg(not(windows))]
            {
                let _ = req;
                Err("当前被控端平台暂不支持 Windows UI Automation".to_owned())
            }
        }
    }
}

/// Evaluates an incoming [`ControlMessage::AgentRequest`], writes sanitized
/// JSONL audit logs + `state.ai_skill.last_audit_summary`, and streams the
/// `<= 32 KiB` [`ControlMessage::AgentResponseChunk`] frames back to the controller.
pub async fn handle_agent_request(
    session: Arc<ControlledSession>,
    data_dir: PathBuf,
    state: Option<Arc<AppState>>,
    service_ctx: Option<ServiceAgentContext>,
    request_id: u64,
    op: AgentOp,
) {
    let peer_label = short_id(&session.remote_id());
    let op_for_audit = op.clone();
    let eval = evaluate_agent_request(&data_dir, session.granted(), service_ctx, op).await;

    let (ok, wire_bytes) = match eval {
        Ok(resp) => match encode_agent_response(&resp) {
            Ok(bytes) => {
                record_agent_audit(
                    &data_dir,
                    state.as_ref(),
                    &peer_label,
                    request_id,
                    &op_for_audit,
                    &Ok(()),
                );
                (true, bytes)
            }
            Err(enc_err) => {
                record_agent_audit(
                    &data_dir,
                    state.as_ref(),
                    &peer_label,
                    request_id,
                    &op_for_audit,
                    &Err(&enc_err),
                );
                (false, enc_err.into_bytes())
            }
        },
        Err(reason) => {
            record_agent_audit(
                &data_dir,
                state.as_ref(),
                &peer_label,
                request_id,
                &op_for_audit,
                &Err(&reason),
            );
            (false, reason.into_bytes())
        }
    };

    let chunks = match chunk_agent_payload(request_id, ok, &wire_bytes) {
        Ok(c) => c,
        Err(err) => chunk_agent_payload(request_id, false, err.as_bytes()).unwrap_or_default(),
    };

    for chunk in chunks {
        if session.send_control(chunk).await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yq_core::protocol::{ScreenshotTarget, UiActionRequest, UiSelector};

    fn sample_ops() -> Vec<AgentOp> {
        vec![
            AgentOp::Exec {
                command: "echo ok".into(),
                timeout_secs: 5,
                cwd: None,
            },
            AgentOp::ListWindows { filter: None },
            AgentOp::Screenshot {
                target: ScreenshotTarget::Primary,
            },
            AgentOp::UiTree {
                hwnd: 123,
                max_depth: 3,
            },
            AgentOp::UiAction(Box::new(UiActionRequest {
                hwnd: 123,
                selector: UiSelector::default(),
                kind: UiActionKind::Focus,
                background: true,
            })),
        ]
    }

    #[tokio::test]
    async fn view_only_session_hard_refuses_every_agent_op() {
        let tmp = tempfile::tempdir().unwrap();
        for op in sample_ops() {
            let err = evaluate_agent_request(tmp.path(), permission::VIEW, None, op)
                .await
                .unwrap_err();
            assert_eq!(err, AGENT_REFUSE_READ_ONLY);
        }
    }

    #[tokio::test]
    async fn allow_terminal_false_and_private_dir_block_exec() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SettingsStore::open(tmp.path()).unwrap();
        let mut settings = store.load().unwrap_or_default();
        settings.allow_terminal = false;
        store.save(&settings).unwrap();

        let err = evaluate_agent_request(
            tmp.path(),
            permission::CONTROL,
            None,
            AgentOp::Exec {
                command: "whoami".into(),
                timeout_secs: 5,
                cwd: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, AGENT_REFUSE_TERMINAL_OFF);

        // `allow_terminal = false` must ALSO refuse `AgentOp::UiAction`!
        let ui_err = evaluate_agent_request(
            tmp.path(),
            permission::CONTROL,
            None,
            AgentOp::UiAction(Box::new(UiActionRequest {
                hwnd: 123,
                selector: UiSelector::default(),
                kind: UiActionKind::Focus,
                background: true,
            })),
        )
        .await
        .unwrap_err();
        assert_eq!(ui_err, AGENT_REFUSE_TERMINAL_OFF);

        // Enable terminal, then verify `%ProgramData%\YQdesk\{private,gnb}` are intercepted.
        settings.allow_terminal = true;
        store.save(&settings).unwrap();

        for blocked_cmd in [
            r#"type "C:\ProgramData\YQdesk\private\account.json""#,
            r"Get-Content %ProgramData%\YQdesk\private\node.key",
            r"dir $env:ProgramData/YQdesk/private",
            r#"type "C:\ProgramData\YQdesk\gnb\gnb.map""#,
            r"Get-Content %ProgramData%\YQdesk\gnb\staged_conf\node.conf",
            r"dir $env:ProgramData/YQdesk/gnb",
        ] {
            let err = evaluate_agent_request(
                tmp.path(),
                permission::CONTROL,
                None,
                AgentOp::Exec {
                    command: blocked_cmd.into(),
                    timeout_secs: 5,
                    cwd: None,
                },
            )
            .await
            .unwrap_err();
            assert_eq!(err, SERVICE_PRIVATE_PATH_REFUSAL_MSG, "cmd: {blocked_cmd}");
        }
    }

    #[tokio::test]
    async fn service_mode_winlogon_lock_screen_hard_refuses_every_agent_op() {
        let tmp = tempfile::tempdir().unwrap();
        let priv_dir = tmp.path().join("private");
        std::fs::create_dir_all(&priv_dir).unwrap();
        let locked_ctx = ServiceAgentContext::with_fake_probe(priv_dir, || {
            Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned())
        });

        for op in sample_ops() {
            let err = evaluate_agent_request(
                tmp.path(),
                permission::CONTROL,
                Some(locked_ctx.clone()),
                op,
            )
            .await
            .unwrap_err();
            assert_eq!(err, SERVICE_LOCKED_REFUSAL_MSG);
        }
    }

    #[test]
    fn audit_log_redacts_secrets_updates_state_and_rotates_at_5_mib() {
        let tmp = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());

        // Pre-fill `agent_audit.log` just under 5 MiB so the next entry rotates it to `.1`.
        let log_path = tmp.path().join("agent_audit.log");
        let rotated_path = tmp.path().join("agent_audit.log.1");
        std::fs::write(&log_path, vec![b'a'; (AGENT_AUDIT_MAX_BYTES as usize) - 16]).unwrap();

        let secret_op = AgentOp::UiAction(Box::new(UiActionRequest {
            hwnd: 99,
            selector: UiSelector::default(),
            kind: UiActionKind::SetValue {
                value: "SuperSecretBankPassword123!".into(),
            },
            background: true,
        }));
        let summary =
            record_agent_audit(tmp.path(), Some(&state), "peer-abc", 7, &secret_op, &Ok(()));

        assert!(!summary.contains("SuperSecretBankPassword123!"));
        assert_eq!(state.snapshot().ai_skill.last_audit_summary, summary);
        assert!(rotated_path.is_file(), "must rotate >5 MiB log to .1");
        let fresh = std::fs::read_to_string(&log_path).unwrap();
        assert!(!fresh.contains("SuperSecretBankPassword123!"));
        assert!(fresh.contains("<redacted:"));
    }
}
