//! 冒烟测试：真实的被控端和主控端进程、真实的窗口，在同一台机器上跑通
//! “出票据 → 连接 → 第一帧”与“连接结束 → 以 0 退出”。需要解锁的桌面
//! 会话和显卡，默认忽略：
//! `cargo test -p yq-app-desktop --test app_smoke -- --ignored --nocapture`。
//!
//! 不触网：被控端 `--relay disabled`（主控端的中继模式跟着票据走）；
//! 不写公钥记录：主控端 `--no-pin`。票据只在本进程内存里传递，任何断言
//! 消息都不带票据文本。被控端和主控端的数据目录都由 `YQDESK_DATA_DIR`
//! 指到各自的临时目录，不碰用户真实的数据。

mod common;

use std::io::Read as _;
use std::time::{Duration, Instant};

use common::*;

/// 等主控端（首帧后自动退出）的期限。
const CONTROLLER_DEADLINE: Duration = Duration::from_secs(20);
/// 被控端被杀之后等主控端退出的期限。被杀的对端不会发出关闭帧，主控端
/// 只能靠传输层的空闲超时察觉（设计文档 7.2：保活 5 s，空闲超时不低于
/// 30 s，这样 10 s 内恢复的断网不会断开会话；实测约 37 s）。期限是空闲
/// 超时加余量（裁决 R40）。
const AFTER_KILL_DEADLINE: Duration = Duration::from_secs(50);

#[test]
#[ignore = "需要桌面会话和显卡"]
fn controller_shows_a_frame_from_a_controlled_process() {
    let exe = env!("CARGO_BIN_EXE_yq-app-desktop");

    // 1. 被控端：禁用中继，1280x720；从标准输出读 `TICKET <票据>`（30 s 期限）。
    let controlled_dir = test_data_dir();
    let mut controlled = start_controlled(exe, &[], &[("YQDESK_DATA_DIR", controlled_dir.path())]);
    let ticket = read_ticket(&mut controlled);

    // 2. 主控端：票据 + --no-pin（不写公钥记录）+ --exit-after-first-frame。
    //    标准错误继承：失败的桌面运行（无显卡、被拒）日志要能看到。
    let controller_dir = test_data_dir();
    let mut controller = start_controller(
        exe,
        &ticket,
        &["--no-pin", "--exit-after-first-frame"],
        &[("YQDESK_DATA_DIR", controller_dir.path())],
    );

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
    let controlled_dir = test_data_dir();
    let mut controlled = start_controlled(exe, &[], &[("YQDESK_DATA_DIR", controlled_dir.path())]);
    let ticket = read_ticket(&mut controlled);

    let controller_dir = test_data_dir();
    let mut controller = start_controller(
        exe,
        &ticket,
        &["--no-pin"],
        &[("YQDESK_DATA_DIR", controller_dir.path())],
    );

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
