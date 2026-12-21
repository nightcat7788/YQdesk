//! 冒烟测试：真实的被控端和主控端进程、真实的窗口，在同一台机器上跑通
//! “出票据 → 连接 → 第一帧”与“连接结束 → 以 0 退出”。需要解锁的桌面
//! 会话和显卡，默认忽略：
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
/// 被控端被杀之后等主控端退出的期限。被杀的对端不会发出关闭帧，主控端
/// 只能靠传输层的空闲超时察觉（设计文档 7.2：保活 5 s，空闲超时不低于
/// 30 s，这样 10 s 内恢复的断网不会断开会话；实测约 37 s）。期限是空闲
/// 超时加余量（裁决 R40）。
const AFTER_KILL_DEADLINE: Duration = Duration::from_secs(50);
/// 等主控端打印 `CONNECTED`（连接建立）的期限。
const CONNECTED_DEADLINE: Duration = Duration::from_secs(30);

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
    let mut controlled = start_controlled(exe);
    let ticket = read_ticket(&mut controlled);

    // 2. 主控端：票据 + --no-pin（不写公钥记录）+ --exit-after-first-frame。
    //    标准错误继承：失败的桌面运行（无显卡、被拒）日志要能看到。
    let controller = match Command::new(exe)
        .args([
            "controller",
            &ticket,
            "--no-pin",
            "--exit-after-first-frame",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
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

/// 连接结束的回归：主控端不带 `--exit-after-first-frame`，等它打印
/// `CONNECTED`（30 s 期限，不依赖首帧）确认连接真的建立之后杀掉被控端；
/// 主控端必须把“连接结束”当作正常收尾，在传输层的空闲超时到期后以 0
/// 退出（期限 50 s）。它不能更早退出：对它来说被杀的对端和一次断网没有
/// 区别，静默就退出会把换网期间的会话断掉（设计文档 7.2，裁决 R40）。
#[test]
#[ignore = "需要桌面会话和显卡"]
fn controller_exits_zero_when_the_connection_ends() {
    let exe = env!("CARGO_BIN_EXE_yq-app-desktop");
    let mut controlled = start_controlled(exe);
    let ticket = read_ticket(&mut controlled);

    let controller = match Command::new(exe)
        .args(["controller", &ticket, "--no-pin"])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(child) => KillOnDrop(child),
        Err(error) => panic!("无法启动主控端 {exe}: {error}"),
    };
    let mut controller = controller;

    // 等 `CONNECTED` 而不是睡固定宽限（评审 A5）：高负载下握手可能比 3 s
    // 慢，固定宽限会让测试因与回归无关的原因失败。
    wait_for_connected(&mut controller);

    let killed_at = Instant::now();
    let _ = controlled.0.kill();
    let _ = controlled.0.wait();

    let deadline = killed_at + AFTER_KILL_DEADLINE;
    let status = loop {
        match controller.0.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => panic!(
                "被控端被杀后主控端没有在 {} s 内退出",
                AFTER_KILL_DEADLINE.as_secs()
            ),
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(error) => panic!("等待主控端退出失败: {error}"),
        }
    };
    assert!(
        status.success(),
        "连接正常结束必须以 0 退出，得到：{status}"
    );
    // KillOnDrop 兜底主控端残留窗口的清理（含断言失败的路径）。
}

/// 从主控端标准输出里等以 `CONNECTED` 开头的一行，期限 30 s（裁决 R34）。
/// 在专用线程上按行读（与 [`read_ticket`] 同一模式）；超时报 panic，
/// 绝不 `unwrap()` 一个限时等待。
fn wait_for_connected(controller: &mut KillOnDrop) {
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

/// 拉起被控端：`--relay disabled --auto-accept control --width 1280
/// --height 720`（`--auto-accept control`：被控端不能一直等人点按钮，冒烟
/// 测试要等的是 `TICKET` 之后的连接）；标准输出接管道（协议行在这里），
/// 标准错误继承，失败时日志可见。
fn start_controlled(exe: &str) -> KillOnDrop {
    match Command::new(exe)
        .args([
            "controlled",
            "--relay",
            "disabled",
            "--auto-accept",
            "control",
            "--width",
            "1280",
            "--height",
            "720",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(child) => KillOnDrop(child),
        Err(error) => panic!("无法启动被控端 {exe}: {error}"),
    }
}

/// 从被控端标准输出里读以 `TICKET ` 开头的一行，期限 30 s。
/// 票据文本是本机运行时秘密：只返回给调用方，不打印、不进断言消息。
fn read_ticket(controlled: &mut KillOnDrop) -> String {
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
