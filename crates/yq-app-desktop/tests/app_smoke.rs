//! 冒烟测试：真实的被控端和主控端进程、真实的窗口，在同一台机器上跑通
//! “出票据 → 连接 → 第一帧”。需要解锁的桌面会话和显卡，默认忽略：
//! `cargo test -p yq-app-desktop --test app_smoke -- --ignored --nocapture`。
//!
//! 不触网：被控端 `--relay disabled`（主控端的中继模式跟着票据走）；
//! 不写公钥记录：主控端 `--no-pin`。票据只在本进程内存里传递，任何断言
//! 消息都不带票据文本。

use std::io::{BufRead, BufReader, Read as _};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

/// 等被控端给出票据的期限。
const TICKET_DEADLINE: Duration = Duration::from_secs(30);
/// 等主控端（首帧后自动退出）的期限。
const CONTROLLER_DEADLINE: Duration = Duration::from_secs(20);

/// `Drop` 时杀掉并回收子进程：断言失败也不能在用户桌面上留孤儿窗口。
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn controller_shows_a_frame_from_a_controlled_process() {
    let exe = env!("CARGO_BIN_EXE_yq-app-desktop");

    // 1. 被控端：禁用中继，1280x720；从标准输出读 `TICKET <票据>`（30 s 期限）。
    let controlled = match Command::new(exe)
        .args([
            "controlled",
            "--relay",
            "disabled",
            "--width",
            "1280",
            "--height",
            "720",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => KillOnDrop(child),
        Err(error) => panic!("无法启动被控端 {exe}: {error}"),
    };
    let mut controlled = controlled;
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
    let ticket = read_ticket(line_rx);

    // 2. 主控端：票据 + --no-pin（不写公钥记录）+ --exit-after-first-frame。
    let controller = match Command::new(exe)
        .args([
            "controller",
            &ticket,
            "--no-pin",
            "--exit-after-first-frame",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => KillOnDrop(child),
        Err(error) => panic!("无法启动主控端 {exe}: {error}"),
    };
    let mut controller = controller;

    // 3. 主控端 20 s 内以 0 退出，标准输出有 FIRST_FRAME <毫秒>，数值有限且 > 0。
    let deadline = Instant::now() + CONTROLLER_DEADLINE;
    let status = loop {
        match controller.0.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                panic!("主控端没有在 {} s 内退出", CONTROLLER_DEADLINE.as_secs())
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(error) => panic!("等待主控端退出失败: {error}"),
        }
    };
    assert!(
        status.success(),
        "主控端退出码非 0（首帧没到，或被拒）：{status}"
    );

    let Some(mut pipe) = controller.0.stdout.take() else {
        panic!("主控端的标准输出没有接上管道");
    };
    let mut output = String::new();
    if let Err(error) = pipe.read_to_string(&mut output) {
        panic!("读主控端标准输出失败: {error}");
    }
    let line = output
        .lines()
        .find(|line| line.starts_with("FIRST_FRAME "))
        .unwrap_or_else(|| {
            panic!(
                "主控端标准输出没有 FIRST_FRAME 行（共 {} 字节）",
                output.len()
            )
        });
    let Some(number_text) = line.strip_prefix("FIRST_FRAME ") else {
        panic!("FIRST_FRAME 行没有数值：{line}");
    };
    let milliseconds: f64 = match number_text.trim().parse() {
        Ok(value) => value,
        Err(error) => panic!("FIRST_FRAME 数值 {number_text:?} 解析失败: {error}"),
    };
    assert!(
        milliseconds.is_finite() && milliseconds > 0.0,
        "FIRST_FRAME 数值必须是有限正数，得到 {milliseconds}"
    );

    // 4. 结束前杀掉被控端——由 KillOnDrop 的 Drop 兜底（含断言失败的路径）。
    let _ = controlled.0.kill();
    let _ = controlled.0.wait();
}

/// 从被控端标准输出里读以 `TICKET ` 开头的一行，期限 30 s。
/// 票据文本是本机运行时秘密：只返回给调用方，不打印、不进断言消息。
fn read_ticket(lines: std::sync::mpsc::Receiver<String>) -> String {
    let deadline = Instant::now() + TICKET_DEADLINE;
    loop {
        let remaining = match deadline.checked_duration_since(Instant::now()) {
            Some(remaining) => remaining,
            None => panic!(
                "{} s 内没有等到被控端的 TICKET 行",
                TICKET_DEADLINE.as_secs()
            ),
        };
        match lines.recv_timeout(remaining) {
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
