//! Subcommand implementations for `yq-cli`: `exec`, `shell`, `cp` (single file
//! & `YQDIR01` recursive folder upload/download), `windows`, `shot`, `ui`, and
//! `skill install`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::mpsc;
use yq_core::agent_client::agent_call;
use yq_core::file::{
    Direction, FileEngine, FileEngineConfig, FileEvent, FileTransport, TREE_STATE_FILE,
    TransferState, is_real_directory, is_symlink_or_reparse,
};
use yq_core::protocol::{
    AGENT_EXEC_MAX_TIMEOUT_SECS, AgentOp, AgentResponse, ControlMessage, FEATURE_FILE_TRANSFER,
    FEATURE_FOLDER_TRANSFER, FEATURE_ULTRA_FILE_TRANSFER, ScreenshotTarget, UiActionRequest,
    permission,
};
use yq_core::skill::{detect_yq_cli_binary, install_ai_skills_to_home, resolve_user_home_dir};

use crate::config::{CliContext, unix_ms_now};
use crate::connect::connect_headless;

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const CP_TRANSFER_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CpEndpoint {
    Local(PathBuf),
    Remote { target: String, path: String },
}

/// Parses a `cp` argument into either a local path (handling Windows drive
/// letters like `C:\foo` or `D:/bar`) or `<target>:<remote_path>`.
pub fn parse_cp_endpoint(raw: &str) -> CpEndpoint {
    let s = raw.trim();
    let bytes = s.as_bytes();

    // Windows drive-letter path (`C:\...`, `C:/...`, or bare `C:`): always local.
    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return CpEndpoint::Local(PathBuf::from(s));
    }

    // Explicit local relative prefixes (`./foo`, `../foo`, `\foo`, `/foo`).
    if s.starts_with("./")
        || s.starts_with(".\\")
        || s.starts_with("../")
        || s.starts_with("..\\")
        || s.starts_with('/')
        || s.starts_with('\\')
    {
        return CpEndpoint::Local(PathBuf::from(s));
    }

    // Bracketed IPv6 remote target: `[fe80::1]:48700:path` or `[fe80::1]:path`.
    if s.starts_with('[')
        && let Some(close_idx) = s.find(']')
    {
        let after_bracket = &s[close_idx + 1..];
        if let Some(rest) = after_bracket.strip_prefix(':') {
            if let Some((maybe_port, tail)) = rest.split_once(':')
                && maybe_port.parse::<u16>().is_ok()
            {
                let target = format!("{}:{maybe_port}", &s[..=close_idx]);
                return CpEndpoint::Remote {
                    target,
                    path: tail.to_owned(),
                };
            }
            return CpEndpoint::Remote {
                target: s[..=close_idx].to_owned(),
                path: rest.to_owned(),
            };
        }
    }

    // `lan:<id_b64>:<remote_path>`
    if let Some(after_lan) = s.strip_prefix("lan:")
        && let Some((id_b64, remote_path)) = after_lan.split_once(':')
    {
        return CpEndpoint::Remote {
            target: format!("lan:{id_b64}"),
            path: remote_path.to_owned(),
        };
    }

    // `ipv4:port:remote_path` vs `<target>:<remote_path>`
    if let Some((head, tail)) = s.split_once(':') {
        if head.contains('.')
            && let Some((port_str, rem_path)) = tail.split_once(':')
            && port_str.parse::<u16>().is_ok()
        {
            return CpEndpoint::Remote {
                target: format!("{head}:{port_str}"),
                path: rem_path.to_owned(),
            };
        }
        if !head.is_empty() {
            return CpEndpoint::Remote {
                target: head.to_owned(),
                path: tail.to_owned(),
            };
        }
    }

    CpEndpoint::Local(PathBuf::from(s))
}

pub fn parse_region_arg(raw: &str) -> Result<(i32, i32, u32, u32), String> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err("区域格式必须为 x,y,w,h（例如 0,0,1280,720）".to_owned());
    }
    let x: i32 = parts[0].parse().map_err(|_| "区域 x 坐标无效".to_owned())?;
    let y: i32 = parts[1].parse().map_err(|_| "区域 y 坐标无效".to_owned())?;
    let w: u32 = parts[2].parse().map_err(|_| "区域宽度 w 无效".to_owned())?;
    let h: u32 = parts[3].parse().map_err(|_| "区域高度 h 无效".to_owned())?;
    if w == 0 || h == 0 {
        return Err("区域宽高必须大于 0".to_owned());
    }
    Ok((x, y, w, h))
}

pub fn parse_xy_arg(raw: &str) -> Result<(i32, i32), String> {
    let (xs, ys) = raw
        .split_once(',')
        .ok_or_else(|| "坐标格式必须为 x,y（例如 120,48）".to_owned())?;
    let x: i32 = xs.trim().parse().map_err(|_| "x 坐标无效".to_owned())?;
    let y: i32 = ys.trim().parse().map_err(|_| "y 坐标无效".to_owned())?;
    Ok((x, y))
}

pub async fn run_exec_command(
    ctx: &CliContext,
    auth_secret: Option<&str>,
    target: &str,
    command: String,
    timeout_secs: u32,
    cwd: Option<String>,
    json_out: bool,
) -> Result<i32, String> {
    let clamped = timeout_secs.clamp(1, AGENT_EXEC_MAX_TIMEOUT_SECS);
    let (node, session) = connect_headless(ctx, target, auth_secret).await?;
    let rpc_timeout = Duration::from_secs(u64::from(clamped) + 10);
    let res = agent_call(
        &session,
        AgentOp::Exec {
            command,
            timeout_secs: clamped,
            cwd,
        },
        rpc_timeout,
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;

    match res {
        Ok(AgentResponse::Exec(exec_res)) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&exec_res).map_err(|e| e.to_string())?
                );
            } else {
                if !exec_res.stdout.is_empty() {
                    print!("{}", exec_res.stdout);
                    if !exec_res.stdout.ends_with('\n') {
                        println!();
                    }
                }
                if !exec_res.stderr.is_empty() {
                    eprint!("{}", exec_res.stderr);
                    if !exec_res.stderr.ends_with('\n') {
                        eprintln!();
                    }
                }
                if exec_res.timed_out {
                    eprintln!("[yq-cli] 命令执行超过 {clamped}s 超时，已终止远端子进程");
                }
            }
            Ok(if exec_res.timed_out && exec_res.exit_code == 0 {
                124
            } else {
                exec_res.exit_code
            })
        }
        Ok(other) => Err(format!("收到非预期的响应类型：{other:?}")),
        Err(err) => Err(err.to_string()),
    }
}

pub async fn run_shell_command(
    ctx: &CliContext,
    auth_secret: Option<&str>,
    target: &str,
) -> Result<i32, String> {
    let (node, session) = connect_headless(ctx, target, auth_secret).await?;
    if session.permission() != permission::CONTROL {
        let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;
        return Err("当前会话仅为只读模式，无法打开交互式终端".to_owned());
    }

    let term_id = 1u32;
    let mut ctrl_rx = session.subscribe_control();
    session
        .send_control(ControlMessage::TerminalOpen {
            term_id,
            cols: 120,
            rows: 32,
        })
        .await
        .map_err(|e| format!("发送打开终端请求失败：{e}"))?;

    let (stdin_tx, mut stdin_rx) = mpsc::channel::<Vec<u8>>(32);
    std::thread::Builder::new()
        .name("yq-cli-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stdin_tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        })
        .map_err(|e| format!("启动本地输入监听线程失败：{e}"))?;

    let mut exit_code = 0i32;
    loop {
        tokio::select! {
            _ = session.wait_closed() => {
                eprintln!("\n[yq-cli] 远控会话已断开");
                break;
            }
            maybe_in = stdin_rx.recv() => match maybe_in {
                Some(bytes) => {
                    if session.send_control(ControlMessage::TerminalData { term_id, data: bytes }).await.is_err() {
                        break;
                    }
                }
                None => {
                    let _ = session.send_control(ControlMessage::TerminalClose { term_id }).await;
                    break;
                }
            },
            msg = ctrl_rx.recv() => match msg {
                Ok(ControlMessage::TerminalOpened { term_id: id, shell }) if id == term_id => {
                    eprintln!("[yq-cli] 远端终端已就绪 ({shell})，输入 exit 退出");
                }
                Ok(ControlMessage::TerminalRefused { term_id: id, reason }) if id == term_id => {
                    let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;
                    return Err(format!("被控端拒绝打开远程终端：{reason}"));
                }
                Ok(ControlMessage::TerminalData { term_id: id, data }) if id == term_id => {
                    let mut out = std::io::stdout().lock();
                    let _ = out.write_all(&data);
                    let _ = out.flush();
                }
                Ok(ControlMessage::TerminalExited { term_id: id, exit_code: code }) if id == term_id => {
                    exit_code = code;
                    break;
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }

    let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;
    Ok(exit_code)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CpResultJson {
    direction: String,
    source: String,
    destination: String,
    bytes: u64,
}

pub async fn run_cp_command(
    ctx: &CliContext,
    auth_secret: Option<&str>,
    src_raw: &str,
    dst_raw: &str,
    json_out: bool,
) -> Result<(), String> {
    let src_ep = parse_cp_endpoint(src_raw);
    let dst_ep = parse_cp_endpoint(dst_raw);

    let (is_upload, target, remote_path, local_path) = match (src_ep, dst_ep) {
        (CpEndpoint::Local(loc), CpEndpoint::Remote { target, path }) => (true, target, path, loc),
        (CpEndpoint::Remote { target, path }, CpEndpoint::Local(loc)) => (false, target, path, loc),
        (CpEndpoint::Local(_), CpEndpoint::Local(_)) => {
            return Err("cp 至少一端须为远端路径（语法：<target>:<path>）".to_owned());
        }
        (CpEndpoint::Remote { .. }, CpEndpoint::Remote { .. }) => {
            return Err("cp 暂不支持两端同时为远端设备，请以本机中转".to_owned());
        }
    };

    if is_upload {
        let md = std::fs::symlink_metadata(&local_path)
            .map_err(|_| format!("本地源路径不存在或无法读取：{}", local_path.display()))?;
        if is_symlink_or_reparse(&md) {
            return Err(format!(
                "安全限制：拒绝传输符号链接或重解析点 {}",
                local_path.display()
            ));
        }
    } else if remote_path.trim().is_empty() {
        return Err(
            "拉取远端文件时必须指定远端绝对路径（例如 <target>:C:\\path\\file）".to_owned(),
        );
    }

    let (node, session) = connect_headless(ctx, &target, auth_secret).await?;
    let session = Arc::new(session);

    // Wait up to 3s for peer `Features` announcement.
    let feat_deadline = Instant::now() + Duration::from_secs(3);
    while !session.peer_features().has(FEATURE_FILE_TRANSFER) && Instant::now() < feat_deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let peer_feat = session.peer_features();
    if !peer_feat.has(FEATURE_FILE_TRANSFER) {
        let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;
        return Err("对端不支持文件传输特性 (FEATURE_FILE_TRANSFER)".to_owned());
    }

    let (recv_dir, desired_final_dst, mut recv_stage_guard) =
        prepare_local_receive_dir(is_upload, &local_path, &remote_path)?;
    let (ev_tx, mut ev_rx) = mpsc::channel::<FileEvent>(64);
    let engine = FileEngine::new(
        Arc::new(Arc::clone(&session)) as Arc<dyn FileTransport>,
        peer_feat,
        FileEngineConfig {
            receive_dir: recv_dir.clone(),
            browse_root: recv_dir.clone(),
            granted_control: session.permission() == permission::CONTROL,
        },
        ev_tx,
    )
    .map_err(|e| format!("初始化文件传输引擎失败：{e}"))?;

    let mut ctrl_sub = session.subscribe_control();
    let eng_ctrl = Arc::clone(&engine);
    let ctrl_pump = tokio::spawn(async move {
        while let Ok(msg) = ctrl_sub.recv().await {
            eng_ctrl.on_control(&msg);
        }
    });

    let eng_stream = Arc::clone(&engine);
    let sess_stream = Arc::clone(&session);
    let stream_pump = tokio::spawn(async move {
        while let Some(recv) = sess_stream.next_file_stream().await {
            eng_stream.on_stream(recv);
        }
    });

    let transfer_res: Result<(String, u64), String> = async {
        if is_upload {
            let is_dir = is_real_directory(&local_path);
            if is_dir
                && !peer_feat.has(FEATURE_FOLDER_TRANSFER)
                && !peer_feat.has(FEATURE_ULTRA_FILE_TRANSFER)
            {
                return Err("对端不支持文件夹传输 (FEATURE_FOLDER_TRANSFER)".to_owned());
            }
            let tid = if is_dir {
                engine
                    .offer_directory(local_path.clone())
                    .await
                    .map_err(|e| format!("发送文件夹失败：{e}"))?
            } else {
                engine
                    .offer(local_path.clone())
                    .await
                    .map_err(|e| format!("发送文件失败：{e}"))?
            };

            let mut last_done = 0u64;
            let mut deadline = tokio::time::Instant::now() + CP_TRANSFER_TIMEOUT;
            loop {
                tokio::select! {
                    _ = session.wait_closed() => return Err("传输中途远控连接断开".to_owned()),
                    _ = tokio::time::sleep_until(deadline) => return Err("文件上传超时（长时间无进度）".to_owned()),
                    ev = ev_rx.recv() => match ev {
                        Some(FileEvent::Update(v)) if v.id == tid => {
                            if v.done > last_done || v.state == TransferState::Paused {
                                last_done = v.done;
                                deadline = tokio::time::Instant::now() + CP_TRANSFER_TIMEOUT;
                            }
                            match v.state {
                                TransferState::Done => {
                                    let dest_desc = if remote_path.trim().is_empty() {
                                        format!("{target}:Downloads/YQdesk/{}", v.name)
                                    } else {
                                        format!("{target}:{} (已接收至 Downloads/YQdesk)", remote_path.trim())
                                    };
                                    return Ok((dest_desc, v.size));
                                }
                                TransferState::Failed => {
                                    return Err(format!("上传失败：{}", v.error.unwrap_or_else(|| "未知原因".into())));
                                }
                                _ => {}
                            }
                        }
                        Some(_) => {}
                        None => return Err("文件引擎事件通道意外关闭".to_owned()),
                    }
                }
            }
        } else {
            engine
                .pull(remote_path.clone())
                .await
                .map_err(|e| format!("发起远端拉取失败：{e}"))?;

            let mut last_done = 0u64;
            let mut deadline = tokio::time::Instant::now() + CP_TRANSFER_TIMEOUT;
            loop {
                tokio::select! {
                    _ = session.wait_closed() => return Err("拉取中途远控连接断开".to_owned()),
                    _ = tokio::time::sleep_until(deadline) => return Err("文件下载超时（长时间无进度）".to_owned()),
                    ev = ev_rx.recv() => match ev {
                        Some(FileEvent::OpResult { error, .. }) if !error.is_empty() => {
                            return Err(format!("远端拒绝拉取：{error}"));
                        }
                        Some(FileEvent::Update(v)) if v.dir == Direction::Recv => {
                            if v.done > last_done || v.state == TransferState::Paused {
                                last_done = v.done;
                                deadline = tokio::time::Instant::now() + CP_TRANSFER_TIMEOUT;
                            }
                            match v.state {
                                TransferState::Done => {
                                    let landed = PathBuf::from(v.local_path.unwrap_or_default());
                                    let final_path = finalize_downloaded_path(
                                        &landed,
                                        desired_final_dst.as_deref(),
                                        v.is_folder,
                                    )?;
                                    if let Some(guard) = recv_stage_guard.as_mut() {
                                        guard.mark_completed();
                                    }
                                    return Ok((final_path.to_string_lossy().into_owned(), v.size));
                                }
                                TransferState::Failed => {
                                    return Err(format!("下载失败：{}", v.error.unwrap_or_else(|| "未知原因".into())));
                                }
                                _ => {}
                            }
                        }
                        Some(_) => {}
                        None => return Err("文件引擎事件通道意外关闭".to_owned()),
                    }
                }
            }
        }
    }
    .await;

    ctrl_pump.abort();
    stream_pump.abort();
    let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;

    let (final_dest, total_bytes) = transfer_res?;
    if json_out {
        let out = CpResultJson {
            direction: if is_upload {
                "upload".into()
            } else {
                "download".into()
            },
            source: src_raw.to_owned(),
            destination: final_dest,
            bytes: total_bytes,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "{}完成 ({total_bytes} B) -> {final_dest}",
            if is_upload { "上传" } else { "下载" }
        );
    }
    Ok(())
}

/// RAII guard cleaning up `.yq-cli-resume-*` renamed-download staging
/// directories on completion, or on error when no resumable partial artifacts
/// (`.part.yq` / `.yq_tree_state.json`) exist. When partial artifacts remain
/// after an interrupted transfer, the deterministic staging directory is
/// preserved so re-running `yq-cli cp` resumes cleanly from the breakpoint.
pub(crate) struct TempRecvStageGuard {
    dir: PathBuf,
    completed: bool,
}

impl TempRecvStageGuard {
    fn mark_completed(&mut self) {
        self.completed = true;
    }
}

impl Drop for TempRecvStageGuard {
    fn drop(&mut self) {
        if self.completed || !dir_has_resumable_artifacts(&self.dir) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn dir_has_resumable_artifacts(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if let Some(name) = p.file_name().and_then(|n| n.to_str())
            && (name.ends_with(".part.yq") || name.ends_with(".part.yq.json"))
        {
            return true;
        }
        if p.is_dir() && p.join(TREE_STATE_FILE).exists() {
            return true;
        }
    }
    false
}

fn remote_basename(remote_path: &str) -> Option<&str> {
    let trimmed = remote_path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    let tail = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    if tail.is_empty() { None } else { Some(tail) }
}

fn names_match_for_resume(local_name: &str, remote_name: &str) -> bool {
    #[cfg(windows)]
    {
        local_name.eq_ignore_ascii_case(remote_name)
    }
    #[cfg(not(windows))]
    {
        local_name == remote_name
    }
}

fn deterministic_resume_stage_dir(parent: &Path, local_path: &Path, remote_path: &str) -> PathBuf {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in local_path
        .to_string_lossy()
        .as_bytes()
        .iter()
        .chain(b"|")
        .chain(remote_path.trim().as_bytes())
    {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    parent.join(format!(".yq-cli-resume-{hash:016x}"))
}

pub(crate) fn prepare_local_receive_dir(
    is_upload: bool,
    local_path: &Path,
    remote_path: &str,
) -> Result<(PathBuf, Option<PathBuf>, Option<TempRecvStageGuard>), String> {
    if is_upload {
        let tmp = std::env::temp_dir().join("yqdesk-cli-up");
        std::fs::create_dir_all(&tmp).map_err(|e| format!("创建临时目录失败：{e}"))?;
        return Ok((tmp, None, None));
    }
    let raw_str = local_path.to_string_lossy();
    let explicit_dir_slash = raw_str.ends_with('/') || raw_str.ends_with('\\');
    let local_name = local_path.file_name().and_then(|n| n.to_str());
    let rem_name = remote_basename(remote_path);
    let same_basename = matches!(
        (local_name, rem_name),
        (Some(ln), Some(rn)) if names_match_for_resume(ln, rn)
    );

    // Resuming an interrupted in-place `tree_sync` folder download when the
    // user re-runs `yq-cli cp peer:C:\BigDir D:\BigDir`.
    if !explicit_dir_slash
        && same_basename
        && local_path.is_dir()
        && local_path.join(TREE_STATE_FILE).exists()
    {
        let parent = local_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建父目录 {} 失败：{e}", parent.display()))?;
        return Ok((parent.to_path_buf(), None, None));
    }

    let looks_like_dir = local_path.is_dir() || explicit_dir_slash;
    if looks_like_dir {
        std::fs::create_dir_all(local_path)
            .map_err(|e| format!("创建本地接收目录 {} 失败：{e}", local_path.display()))?;
        Ok((local_path.to_path_buf(), None, None))
    } else if same_basename && !local_path.exists() {
        // Receive directly into `parent` so `.part.yq` and `tree_sync`
        // `<root_name>` live in-place and resume seamlessly on re-run.
        let parent = local_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建父目录 {} 失败：{e}", parent.display()))?;
        Ok((parent.to_path_buf(), None, None))
    } else {
        let parent = local_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建父目录 {} 失败：{e}", parent.display()))?;
        let stage = deterministic_resume_stage_dir(parent, local_path, remote_path);
        std::fs::create_dir_all(&stage)
            .map_err(|e| format!("创建暂存目录 {} 失败：{e}", stage.display()))?;
        let guard = TempRecvStageGuard {
            dir: stage.clone(),
            completed: false,
        };
        Ok((stage, Some(local_path.to_path_buf()), Some(guard)))
    }
}

pub(crate) fn finalize_downloaded_path(
    landed: &Path,
    desired: Option<&Path>,
    is_folder: bool,
) -> Result<PathBuf, String> {
    let Some(target) = desired else {
        return Ok(landed.to_path_buf());
    };
    if landed == target {
        return Ok(target.to_path_buf());
    }
    let stage_parent = landed.parent().map(Path::to_path_buf);
    if target.exists() {
        if !is_folder && target.is_file() {
            let _ = std::fs::remove_file(target);
        } else {
            return Err(format!("目标路径已存在目录：{}", target.display()));
        }
    }
    std::fs::rename(landed, target).map_err(|e| {
        format!(
            "移动下载结果 {} -> {} 失败：{e}",
            landed.display(),
            target.display()
        )
    })?;
    if let Some(sp) = stage_parent {
        let _ = std::fs::remove_dir(&sp);
    }
    Ok(target.to_path_buf())
}

pub async fn run_windows_command(
    ctx: &CliContext,
    auth_secret: Option<&str>,
    target: &str,
    filter: Option<String>,
    json_out: bool,
) -> Result<(), String> {
    let (node, session) = connect_headless(ctx, target, auth_secret).await?;
    let res = agent_call(
        &session,
        AgentOp::ListWindows { filter },
        DEFAULT_RPC_TIMEOUT,
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;

    match res {
        Ok(AgentResponse::ListWindows(list)) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list.windows).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "{:<12} {:<22} {:<22} {:<8} TITLE",
                    "HWND", "PROCESS", "BOUNDS", "STATE"
                );
                for w in &list.windows {
                    let st = if w.focused {
                        "focused"
                    } else if w.minimized {
                        "min"
                    } else {
                        "normal"
                    };
                    let bounds = format!("{},{} {}x{}", w.x, w.y, w.width, w.height);
                    println!(
                        "{:<12} {:<22} {:<22} {:<8} {}",
                        w.hwnd, w.process, bounds, st, w.title
                    );
                }
            }
            Ok(())
        }
        Ok(other) => Err(format!("收到非预期的响应类型：{other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ShotResultJson {
    path: String,
    width: u32,
    height: u32,
    bytes: usize,
}

pub async fn run_shot_command(
    ctx: &CliContext,
    auth_secret: Option<&str>,
    target: &str,
    out_path: Option<PathBuf>,
    shot_target: ScreenshotTarget,
    json_out: bool,
) -> Result<(), String> {
    let dest = out_path.unwrap_or_else(|| PathBuf::from(format!("yq-shot-{}.png", unix_ms_now())));
    let (node, session) = connect_headless(ctx, target, auth_secret).await?;
    let res = agent_call(
        &session,
        AgentOp::Screenshot {
            target: shot_target,
        },
        Duration::from_secs(45),
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;

    match res {
        Ok(AgentResponse::Screenshot(shot)) => {
            if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
            }
            std::fs::write(&dest, &shot.png)
                .map_err(|e| format!("写入 PNG 文件 {} 失败：{e}", dest.display()))?;
            if json_out {
                let info = ShotResultJson {
                    path: dest.to_string_lossy().into_owned(),
                    width: shot.width,
                    height: shot.height,
                    bytes: shot.png.len(),
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&info).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "已保存截屏: {} ({}x{}, {} B)",
                    dest.display(),
                    shot.width,
                    shot.height,
                    shot.png.len()
                );
            }
            Ok(())
        }
        Ok(other) => Err(format!("收到非预期的响应类型：{other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

pub async fn run_ui_tree_command(
    ctx: &CliContext,
    auth_secret: Option<&str>,
    target: &str,
    hwnd: u64,
    max_depth: u8,
    json_out: bool,
) -> Result<(), String> {
    let (node, session) = connect_headless(ctx, target, auth_secret).await?;
    let res = agent_call(
        &session,
        AgentOp::UiTree { hwnd, max_depth },
        DEFAULT_RPC_TIMEOUT,
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;

    match res {
        Ok(AgentResponse::UiTree(tree)) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&tree).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "HWND {} — \"{}\" (nodes={}{})",
                    tree.hwnd,
                    tree.window_title,
                    tree.nodes.len(),
                    if tree.truncated { ", truncated" } else { "" }
                );
                for n in &tree.nodes {
                    let indent = "  ".repeat(n.node_id.matches('.').count());
                    let aid = if n.automation_id.is_empty() {
                        String::new()
                    } else {
                        format!(" aid={}", n.automation_id)
                    };
                    let val = n
                        .value
                        .as_deref()
                        .filter(|v| !v.is_empty())
                        .map(|v| format!(" val=\"{v}\""))
                        .unwrap_or_default();
                    println!(
                        "{indent}[{}] {} \"{}\" ({},{} {}x{}){}{}",
                        n.node_id,
                        n.control_type,
                        n.name,
                        n.bounds.x,
                        n.bounds.y,
                        n.bounds.width,
                        n.bounds.height,
                        aid,
                        val
                    );
                }
            }
            Ok(())
        }
        Ok(other) => Err(format!("收到非预期的响应类型：{other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

pub async fn run_ui_action_command(
    ctx: &CliContext,
    auth_secret: Option<&str>,
    target: &str,
    req: UiActionRequest,
    json_out: bool,
) -> Result<(), String> {
    let (node, session) = connect_headless(ctx, target, auth_secret).await?;
    let res = agent_call(
        &session,
        AgentOp::UiAction(Box::new(req)),
        DEFAULT_RPC_TIMEOUT,
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;

    match res {
        Ok(AgentResponse::UiAction(act)) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&act).map_err(|e| e.to_string())?
                );
            } else {
                println!("[OK] HWND {} ({}) -> {}", act.hwnd, act.method, act.detail);
            }
            Ok(())
        }
        Ok(other) => Err(format!("收到非预期的响应类型：{other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SkillInstallJson {
    cli_path: String,
    installed_targets: Vec<String>,
    written_files: Vec<String>,
}

pub fn run_skill_install_command(
    data_dir: Option<&Path>,
    home_override: Option<&Path>,
    json_out: bool,
) -> Result<(), String> {
    let home = match home_override {
        Some(h) => h.to_path_buf(),
        None => resolve_user_home_dir()
            .ok_or_else(|| "未能识别用户主目录 (USERPROFILE / HOME)".to_owned())?,
    };
    let cli_bin = detect_yq_cli_binary(data_dir).map(|p| p.to_string_lossy().into_owned());
    let (targets, paths) = install_ai_skills_to_home(&home, cli_bin.as_deref())?;
    let path_strs: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

    if json_out {
        let payload = SkillInstallJson {
            cli_path: cli_bin.unwrap_or_else(|| "yq-cli".to_owned()),
            installed_targets: targets,
            written_files: path_strs,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
        );
    } else {
        println!("已成功写入 {} 个 AI 助手 Skill：", targets.len());
        for (label, p) in targets.iter().zip(&path_strs) {
            println!("  - {label}: {p}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_recv_stage_guard_cleans_staging_dir_with_partial_files_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let target_file = tmp.path().join("renamed_report.pdf");
        let stage_dir = {
            let (recv_dir, desired, guard) =
                prepare_local_receive_dir(false, &target_file, r"C:\Remote\report.pdf").unwrap();
            assert_eq!(desired, Some(target_file.clone()));
            assert!(guard.is_some());
            assert!(recv_dir.is_dir());
            std::fs::write(recv_dir.join("partial.part"), b"incomplete").unwrap();
            recv_dir
        };
        assert!(
            !stage_dir.exists(),
            "TempRecvStageGuard must remove staging directory when no resumable .part.yq exists"
        );
    }

    #[test]
    fn resumable_stage_dir_is_preserved_for_part_yq_and_cleaned_on_completion() {
        let tmp = tempfile::tempdir().unwrap();
        let target_file = tmp.path().join("renamed.bin");
        let remote = r"C:\Remote\source.bin";

        let stage_dir = {
            let (recv_dir, desired, guard) =
                prepare_local_receive_dir(false, &target_file, remote).unwrap();
            assert_eq!(desired, Some(target_file.clone()));
            assert!(guard.is_some());
            std::fs::write(recv_dir.join("source.bin.part.yq"), b"checkpoint").unwrap();
            recv_dir
        };
        assert!(
            stage_dir.exists(),
            "deterministic staging dir must remain when .part.yq exists for resume"
        );

        let (recv_dir_2, _, mut guard_2) =
            prepare_local_receive_dir(false, &target_file, remote).unwrap();
        assert_eq!(
            recv_dir_2, stage_dir,
            "re-running cp with the same target must reuse the deterministic resume stage dir"
        );
        let landed = recv_dir_2.join("source.bin");
        std::fs::write(&landed, b"complete").unwrap();
        let _ = std::fs::remove_file(recv_dir_2.join("source.bin.part.yq"));
        let final_path = finalize_downloaded_path(&landed, Some(&target_file), false).unwrap();
        assert_eq!(final_path, target_file);
        guard_2.as_mut().unwrap().mark_completed();
        drop(guard_2);
        assert!(!stage_dir.exists());
        assert_eq!(std::fs::read(&target_file).unwrap(), b"complete");
    }

    #[test]
    fn prepare_local_receive_dir_resumes_in_place_tree_sync_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dst_folder = tmp.path().join("Dataset");
        let remote = r"C:\Remote\Dataset";

        // First run: destination does not exist yet -> receives directly into parent.
        let (recv1, desired1, guard1) =
            prepare_local_receive_dir(false, &dst_folder, remote).unwrap();
        assert_eq!(recv1, tmp.path());
        assert!(desired1.is_none());
        assert!(guard1.is_none());

        // Simulate interrupted tree_sync creating `<parent>/Dataset/.yq_tree_state.json`.
        std::fs::create_dir_all(&dst_folder).unwrap();
        std::fs::write(dst_folder.join(TREE_STATE_FILE), b"{}").unwrap();

        // Second run with identical args -> detects tree_sync state and resumes in-place into `parent`!
        let (recv2, desired2, guard2) =
            prepare_local_receive_dir(false, &dst_folder, remote).unwrap();
        assert_eq!(recv2, tmp.path());
        assert!(desired2.is_none());
        assert!(guard2.is_none());
    }

    #[tokio::test]
    async fn cp_tree_sync_directory_and_resumed_download_over_loopback() {
        use yq_core::testutil::connected_pair_announcing;

        let tmp = tempfile::tempdir().unwrap();
        let remote_root = tmp.path().join("remote_root");
        let src_dir = remote_root.join("ProjectTree");
        std::fs::create_dir_all(src_dir.join("sub")).unwrap();
        std::fs::write(src_dir.join("a.txt"), b"hello tree sync").unwrap();
        std::fs::write(src_dir.join("sub").join("b.bin"), vec![0x5a; 4096]).unwrap();

        let local_dst = tmp.path().join("local_out").join("ProjectTree");
        // Pre-seed one intact file + tree state to simulate resuming an interrupted directory pull.
        std::fs::create_dir_all(&local_dst).unwrap();
        std::fs::write(local_dst.join("a.txt"), b"hello tree sync").unwrap();
        std::fs::write(local_dst.join(TREE_STATE_FILE), b"{\"version\":1}").unwrap();

        let feats = FEATURE_FILE_TRANSFER | FEATURE_FOLDER_TRANSFER | FEATURE_ULTRA_FILE_TRANSFER;
        let (controlled, controller) =
            connected_pair_announcing(permission::CONTROL, feats, feats).await;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !controller.peer_features().has(FEATURE_ULTRA_FILE_TRANSFER)
            || !controlled.peer_features().has(FEATURE_ULTRA_FILE_TRANSFER)
        {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let (ctrl_ev_tx, mut ctrl_ev_rx) = mpsc::channel::<FileEvent>(64);
        let (rem_ev_tx, _rem_ev_rx) = mpsc::channel::<FileEvent>(64);
        let remote_path_str = src_dir.to_string_lossy().into_owned();
        let (recv_dir, desired, mut guard) =
            prepare_local_receive_dir(false, &local_dst, &remote_path_str).unwrap();
        assert_eq!(recv_dir, tmp.path().join("local_out"));

        let ctrl_eng = FileEngine::new(
            Arc::new(Arc::clone(&controller)) as Arc<dyn FileTransport>,
            controller.peer_features(),
            FileEngineConfig {
                receive_dir: recv_dir.clone(),
                browse_root: recv_dir,
                granted_control: true,
            },
            ctrl_ev_tx,
        )
        .unwrap();
        let rem_eng = FileEngine::new(
            Arc::new(Arc::clone(&controlled)) as Arc<dyn FileTransport>,
            controlled.peer_features(),
            FileEngineConfig {
                receive_dir: remote_root.clone(),
                browse_root: remote_root.clone(),
                granted_control: true,
            },
            rem_ev_tx,
        )
        .unwrap();

        let mut c_ctrl = controller.subscribe_control();
        let ce1 = Arc::clone(&ctrl_eng);
        let t1 = tokio::spawn(async move {
            while let Ok(m) = c_ctrl.recv().await {
                ce1.on_control(&m);
            }
        });
        let cs1 = Arc::clone(&controller);
        let ce2 = Arc::clone(&ctrl_eng);
        let t2 = tokio::spawn(async move {
            while let Some(s) = cs1.next_file_stream().await {
                ce2.on_stream(s);
            }
        });
        let mut r_ctrl = controlled.subscribe_control();
        let re1 = Arc::clone(&rem_eng);
        let t3 = tokio::spawn(async move {
            while let Ok(m) = r_ctrl.recv().await {
                re1.on_control(&m);
            }
        });
        let rs1 = Arc::clone(&controlled);
        let re2 = Arc::clone(&rem_eng);
        let t4 = tokio::spawn(async move {
            while let Ok(Some(inc)) = rs1.next_incoming().await {
                if let yq_core::transport::controlled::Incoming::File(s) = inc {
                    re2.on_stream(s);
                }
            }
        });

        ctrl_eng.pull(remote_path_str).await.unwrap();
        let done_view = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(ev) = ctrl_ev_rx.recv().await {
                if let FileEvent::Update(v) = ev
                    && v.dir == Direction::Recv
                    && v.state == TransferState::Done
                {
                    return v;
                }
            }
            panic!("file event channel closed before tree_sync completed");
        })
        .await
        .unwrap();

        assert!(
            done_view.is_folder,
            "ultra directory pull must set is_folder = true"
        );
        let landed = PathBuf::from(done_view.local_path.unwrap());
        let final_dst =
            finalize_downloaded_path(&landed, desired.as_deref(), done_view.is_folder).unwrap();
        if let Some(g) = guard.as_mut() {
            g.mark_completed();
        }
        assert_eq!(final_dst, local_dst);
        assert_eq!(
            std::fs::read(final_dst.join("a.txt")).unwrap(),
            b"hello tree sync"
        );
        assert_eq!(
            std::fs::read(final_dst.join("sub").join("b.bin")).unwrap(),
            vec![0x5a; 4096]
        );

        t1.abort();
        t2.abort();
        t3.abort();
        t4.abort();
    }
}
