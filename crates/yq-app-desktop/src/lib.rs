//! `yq-app-desktop` 库：命令行解析、选项转换、数据目录与 UI 线程句柄。
//!
//! 解析放在库里（`main.rs` 只调 `Cli::parse()`）；被控端/主控端的运行逻辑由
//! Task 17b 以 `pub mod` 的形式接在 `lib.rs` 上。

pub mod auth_ui;
pub mod controlled;
mod controlled_shell;
pub mod controller;
pub mod file_transfer;
pub mod paths;
pub mod security_ui;
pub mod settings_ui;
mod sound;
pub mod stream_input;
pub mod stream_panel;
pub mod supervise;
pub mod ui;

use std::io::Read as _;

use std::time::Duration;

use clap::{Parser, Subcommand};
use yq_core::transport::RelayOpt;

/// 进程退出前等 tokio 后台阻塞任务收尾的上限。被控端等待期间在后台建媒
/// 体、主控端在后台预建解码器，会话结束时它们可能还在跑；运行时不再无限
/// 期等它们（默认的 `Drop` 会等），最多等这么久。
pub(crate) const RUNTIME_SHUTDOWN_BOUND: Duration = Duration::from_secs(2);

/// `yq-app-desktop` 的命令行。
#[derive(Parser, Debug)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

impl Cli {
    /// 无参数启动（资源管理器直接双击 `.exe`）默认进入主窗口（`controlled` 默认配置）。
    pub fn command_or_default(self) -> Command {
        self.command
            .unwrap_or_else(|| Command::Controlled(ControlledArgs::default()))
    }
}

/// 子命令。
#[derive(Subcommand, Debug)]
pub enum Command {
    /// 被控端：显示票据，等待主控端连接。
    Controlled(ControlledArgs),
    /// 主控端：用票据连接，显示串流窗口。
    Controller(ControllerArgs),
}

/// `--auto-accept` 的取值：被控端收到连接请求时是否跳过授权提示（只给基准
/// 和测试用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoAccept {
    /// 每次询问（默认）。
    Off,
    /// 自动允许观看。
    View,
    /// 自动允许控制。
    Control,
}

/// `controlled` 子命令的参数。
#[derive(clap::Args, Debug)]
pub struct ControlledArgs {
    /// 中继选择：`disabled`（仅直连）或 `default`（公共中继）。
    #[arg(long, default_value = "default")]
    pub relay: String,
    /// 要采集的显示器序号。
    #[arg(long, default_value_t = 0)]
    pub display: u8,
    /// 采集画面宽度（像素）。
    #[arg(long, default_value_t = 1920)]
    pub width: u16,
    /// 采集画面高度（像素）。
    #[arg(long, default_value_t = 1080)]
    pub height: u16,
    /// 目标视频码率（kbit/s）。
    #[arg(long, default_value_t = 8000)]
    pub bitrate_kbps: u32,
    /// 授权提示的自动应答：`off`（每次询问）、`view`（自动允许观看）或
    /// `control`（自动允许控制）。
    #[arg(long, default_value = "off")]
    pub auto_accept: String,
}

impl Default for ControlledArgs {
    fn default() -> Self {
        Self {
            relay: "default".into(),
            display: 0,
            width: 1920,
            height: 1080,
            bitrate_kbps: 8000,
            auto_accept: "off".into(),
        }
    }
}

/// 主控端向被控端申请的权限。
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionArg {
    /// 只看。
    View,
    /// 看并操作。
    Control,
}

/// `controller` 子命令的参数。
#[derive(clap::Args, Debug)]
pub struct ControllerArgs {
    /// 被控端给出的连接票据。`--ticket-stdin` 时省略（二选一）。
    pub ticket: Option<String>,
    /// 从标准输入读连接票据（读到 EOF），位置参数省略。票据是本机的运行
    /// 秘密：放在命令行上，同用户的任何进程都能从进程列表里读到；从管道
    /// 递就没有这个暴露。主窗口的「连接」走这条路。
    #[arg(long)]
    pub ticket_stdin: bool,
    /// 跳过身份固定（只给冒烟测试用）。
    #[arg(long)]
    pub no_pin: bool,
    /// 首帧解码后打印 `FIRST_FRAME <毫秒>` 并退出（只给冒烟测试用）。
    #[arg(long)]
    pub exit_after_first_frame: bool,
    /// 向被控端申请的权限：`view`（只看）或 `control`（看并操作）。能不能
    /// 控制以被控端实际授予的为准。
    #[arg(long, value_enum, default_value_t = PermissionArg::Control)]
    pub permission: PermissionArg,
    /// 连接建立后自动装配文件会话并打开文件传输窗口（设备页的「文件传输」
    /// 入口走这条路，Task 10；对端没宣告特性位或只读授予时静默不来）。
    #[arg(long)]
    pub files: bool,
}

/// 被控端校验后的选项。
#[derive(Debug, Clone)]
pub struct ControlledOpts {
    pub relay: RelayOpt,
    pub display: u8,
    pub width: u16,
    pub height: u16,
    pub bitrate_kbps: u32,
    pub auto_accept: AutoAccept,
}

/// 主控端选项。
#[derive(Debug, Clone)]
pub struct ControllerOpts {
    /// 连接目标（Task 10）：票据文本、目录短 ID（带可选验证码）或局域网
    /// 地址。
    pub target: crate::controller::ConnectTarget,
    pub no_pin: bool,
    pub exit_after_first_frame: bool,
    /// 申请的权限（协议常量）；能不能控制看会话授予的。
    pub permission: u8,
    /// 连接建立后自动装配文件会话并打开文件传输窗口（设备页的入口）。
    pub files: bool,
    /// 主进程路径（Task 10，裁决 R-2A-8）：串流窗口骑在主窗口的事件循环
    /// 上。真值为真时不写协议行（标准输出是被控端的 TICKET 协议流）、不
    /// 起本机剪贴板三件套（主进程自己可能正开着被控端的剪贴板同步，一个
    /// 进程两套同步会把两台机器的剪贴板搅在一起）、失败窗口不留 3 s（不
    /// 阻塞主窗口）。
    pub in_process: bool,
}

impl TryFrom<ControlledArgs> for ControlledOpts {
    type Error = AppError;

    fn try_from(args: ControlledArgs) -> Result<Self, Self::Error> {
        let relay = match args.relay.as_str() {
            "disabled" => RelayOpt::Disabled,
            "default" => RelayOpt::Default,
            other => {
                return Err(AppError::Startup(format!(
                    "未知的 --relay 值 {other:?}：可选 disabled（仅直连）或 default（公共中继）"
                )));
            }
        };
        let auto_accept = match args.auto_accept.as_str() {
            "off" => AutoAccept::Off,
            "view" => AutoAccept::View,
            "control" => AutoAccept::Control,
            other => {
                return Err(AppError::Startup(format!(
                    "未知的 --auto-accept 值 {other:?}：可选 off（每次询问）、view（自动允许观看）或 control（自动允许控制）"
                )));
            }
        };
        Ok(Self {
            relay,
            display: args.display,
            width: args.width,
            height: args.height,
            bitrate_kbps: args.bitrate_kbps,
            auto_accept,
        })
    }
}

impl TryFrom<ControllerArgs> for ControllerOpts {
    type Error = AppError;

    fn try_from(args: ControllerArgs) -> Result<Self, Self::Error> {
        // 票据二选一：位置参数（今天的命令行用法，冒烟测试靠它）或标准输入
        // （主窗口的「连接」走这条：票据不上进程列表）。两者都给或都不给
        // 都按启动错误拒绝。
        let ticket = match (args.ticket, args.ticket_stdin) {
            (Some(ticket), false) => ticket,
            (None, true) => {
                let mut ticket = String::new();
                std::io::stdin()
                    .read_to_string(&mut ticket)
                    .map_err(|e| AppError::Startup(format!("从标准输入读票据：{e}")))?;
                ticket
            }
            _ => {
                return Err(AppError::Startup(
                    "controller 需要一个连接票据：位置参数或 --ticket-stdin（二选一）".into(),
                ));
            }
        };
        Ok(Self {
            target: crate::controller::ConnectTarget::Ticket(ticket),
            no_pin: args.no_pin,
            exit_after_first_frame: args.exit_after_first_frame,
            permission: match args.permission {
                PermissionArg::View => yq_core::protocol::permission::VIEW,
                PermissionArg::Control => yq_core::protocol::permission::CONTROL,
            },
            files: args.files,
            in_process: false,
        })
    }
}

/// 应用层错误。
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("startup: {0}")]
    Startup(String),
    #[error(transparent)]
    Connect(#[from] yq_core::transport::controller::ConnectError),
    #[error(transparent)]
    Platform(#[from] yq_core::platform::PlatformError),
    /// 访问密码的门槛（R-2A-6：不足 [`yq_core::auth::FIXED_PASSWORD_MIN_LEN`]
    /// 的 `TooShort` 等）——界面把它翻成那行说明文案（Task 11）。
    #[error("password: {0}")]
    Password(#[from] yq_core::auth::AuthError),
    #[error("stream ended: {0}")]
    Stream(String),
}
