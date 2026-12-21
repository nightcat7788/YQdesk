//! 桌面测试共用的辅助：拉起被控端/主控端子进程、读协议行。进程在 `Drop`
//! 时被杀（断言失败也不留孤儿窗口）；数据目录用 `YQDESK_DATA_DIR` 指到
//! 各自的临时目录，不碰用户真实的数据。测试目标各自编译一份 `common`，
//! 不是每个目标都用全部辅助，故放行 dead_code。
#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

/// 等被控端给出票据的期限。
pub const TICKET_DEADLINE: Duration = Duration::from_secs(30);
/// 等主控端打印 `CONNECTED`（连接建立）的期限。
pub const CONNECTED_DEADLINE: Duration = Duration::from_secs(30);

/// `Drop` 时杀掉并回收子进程：断言失败也不能在用户桌面上留孤儿窗口。
pub struct KillOnDrop(pub Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 一个进程独用的临时数据目录：调用方把它放进 `env` 里传下去，`TempDir`
/// 活到测试结束（进程先被杀、目录后删除）。
pub fn test_data_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("创建临时数据目录失败")
}

/// 拉起被控端：`controlled --relay disabled --width 1280 --height 720
/// --auto-accept control`（`--auto-accept control`：被控端不能一直等人点
/// 按钮，测试要等的是 `TICKET` 之后的连接），再接 `extra_args`，再设
/// `env`。标准输出接管道（协议行在这里），标准错误继承，失败时日志可见。
pub fn start_controlled(exe: &str, extra_args: &[&str], env: &[(&str, &Path)]) -> KillOnDrop {
    let mut command = Command::new(exe);
    command
        .args([
            "controlled",
            "--relay",
            "disabled",
            "--width",
            "1280",
            "--height",
            "720",
            "--auto-accept",
            "control",
        ])
        .args(extra_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for (name, value) in env {
        command.env(name, value);
    }
    match command.spawn() {
        Ok(child) => KillOnDrop(child),
        Err(error) => panic!("无法启动被控端 {exe}: {error}"),
    }
}

/// 拉起主控端：`controller <票据>`，再接 `extra_args`，再设 `env`。
/// 标准输出接管道（协议行在这里），标准错误继承，失败时日志可见。
pub fn start_controller(
    exe: &str,
    ticket: &str,
    extra_args: &[&str],
    env: &[(&str, &Path)],
) -> KillOnDrop {
    let mut command = Command::new(exe);
    command
        .args(["controller", ticket])
        .args(extra_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for (name, value) in env {
        command.env(name, value);
    }
    match command.spawn() {
        Ok(child) => KillOnDrop(child),
        Err(error) => panic!("无法启动主控端 {exe}: {error}"),
    }
}

/// 从被控端标准输出里读以 `TICKET ` 开头的一行，期限 30 s。
/// 票据文本是本机运行时秘密：只返回给调用方，不打印、不进断言消息。
pub fn read_ticket(controlled: &mut KillOnDrop) -> String {
    let Some(stdout) = controlled.0.stdout.take() else {
        panic!("被控端的标准输出没有接上管道");
    };
    let (line_tx, line_rx) = channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if line_tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let deadline = Instant::now() + TICKET_DEADLINE;
    loop {
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(remaining) => remaining,
            None => panic!(
                "{} s 内没有等到被控端的 TICKET 行",
                TICKET_DEADLINE.as_secs()
            ),
        };
        match line_rx.recv_timeout(remaining) {
            Ok(line) if line.starts_with("TICKET ") => {
                let ticket = line["TICKET ".len()..].trim().to_string();
                assert!(
                    ticket.starts_with("YQ1."),
                    "票据行的格式不对（应为 YQ1. 开头，长度 {}）",
                    ticket.len()
                );
                return ticket;
            }
            // 标准输出只应有协议行；其他行忽略，继续等。
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!(
                    "{} s 内没有等到被控端的 TICKET 行",
                    TICKET_DEADLINE.as_secs()
                )
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("被控端在给出 TICKET 之前就退出了")
            }
        }
    }
}

/// 从主控端标准输出里等以 `CONNECTED` 开头的一行，期限 30 s（裁决 R34）。
/// 在专用线程上按行读（与 [`read_ticket`] 同一模式）；超时报 panic，
/// 绝不 `unwrap()` 一个限时等待。
pub fn wait_for_connected(controller: &mut KillOnDrop) {
    let Some(stdout) = controller.0.stdout.take() else {
        panic!("主控端的标准输出没有接上管道");
    };
    let (line_tx, line_rx) = channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if line_tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let deadline = Instant::now() + CONNECTED_DEADLINE;
    loop {
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(remaining) => remaining,
            None => panic!(
                "{} s 内没有等到主控端的 CONNECTED 行",
                CONNECTED_DEADLINE.as_secs()
            ),
        };
        match line_rx.recv_timeout(remaining) {
            Ok(line) if line.starts_with("CONNECTED") => return,
            // 标准输出只应有协议行；其他行忽略，继续等。
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!(
                "{} s 内没有等到主控端的 CONNECTED 行",
                CONNECTED_DEADLINE.as_secs()
            ),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("主控端在给出 CONNECTED 之前就退出了")
            }
        }
    }
}
