//! `yq-app-desktop` 进程入口：先开 DPI 感知（必须在任何窗口之前），再起日志
//! （标准错误 + `data_dir()/yqdesk.log`），解析命令行后分发到被控端/主控端（无参数双击默认进入主窗口）。
//!
//! 标准输出只承载协议行（`TICKET …`、`CONNECTED`、`FIRST_FRAME …`）；日志与
//! 人为消息一律走标准错误。`run` 返回 `Err` 时打印错误并以非 0 退出码结束。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use clap::Parser as _;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

use yq_app_desktop::controlled;
use yq_app_desktop::controller;
use yq_app_desktop::{Cli, Command, ControlledOpts, ControllerOpts};

fn main() {
    // DPI 感知必须发生在任何窗口创建之前；失败不致命（窗口只是可能被系统
    // 缩放），说明一声继续跑。
    if let Err(error) = yq_platform_windows::dpi::enable_per_monitor_v2() {
        eprintln!("yq-app-desktop: 设置每显示器 DPI 感知失败：{error}");
    }
    init_tracing();

    let cli = Cli::parse();
    let result = match cli.command_or_default() {
        Command::Controlled(args) => match ControlledOpts::try_from(args) {
            Ok(opts) => controlled::run(opts),
            Err(error) => Err(error),
        },
        Command::Controller(args) => match ControllerOpts::try_from(args) {
            Ok(opts) => controller::run(opts),
            Err(error) => Err(error),
        },
    };

    if let Err(error) = result {
        eprintln!("yq-app-desktop: {error}");
        // 立即结束进程：不再等待任何线程（界面看护线程等随进程消亡）。
        std::process::exit(1);
    }
}

/// 日志：一层 fmt 写标准错误，一层 fmt 追加到 `data_dir()/yqdesk.log`；
/// 级别取 `RUST_LOG`（默认 `info`）。日志文件打不开只说明一声，继续用
/// 标准错误——缺日志文件不能挡着应用跑起来。
fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false);

    let log_path = match yq_app_desktop::paths::data_dir() {
        Ok(dir) => dir.join("yqdesk.log"),
        Err(error) => {
            eprintln!("yq-app-desktop: 无法定位数据目录（{error}），日志只写标准错误");
            tracing_subscriber::registry()
                .with(filter)
                .with(stderr_layer)
                .init();
            return;
        }
    };

    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path);
    match file {
        Ok(file) => {
            tracing_subscriber::registry()
                .with(filter)
                .with(stderr_layer)
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_writer(std::sync::Mutex::new(file))
                        .with_ansi(false),
                )
                .init();
        }
        Err(error) => {
            eprintln!(
                "yq-app-desktop: 无法打开日志文件 {}（{error}），日志只写标准错误",
                log_path.display()
            );
            tracing_subscriber::registry()
                .with(filter)
                .with(stderr_layer)
                .init();
        }
    }
}
