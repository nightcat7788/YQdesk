//! `yq-cli`: standalone lightweight YQdesk command-line client & AI Agent tool.

mod config;
mod connect;
mod ops;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use yq_core::protocol::{
    AGENT_EXEC_DEFAULT_TIMEOUT_SECS, ScreenshotTarget, UiActionKind, UiActionRequest,
    UiMouseButton, UiSelector,
};

use crate::config::CliContext;
use crate::connect::{run_devices_command, run_doctor_command};
use crate::ops::{
    parse_region_arg, parse_xy_arg, run_cp_command, run_exec_command, run_shell_command,
    run_shot_command, run_skill_install_command, run_ui_action_command, run_ui_tree_command,
    run_windows_command,
};

#[derive(Debug, Parser)]
#[command(
    name = "yq-cli",
    version,
    about = "YQdesk standalone remote control, file transfer & AI Agent GUI automation CLI"
)]
struct Cli {
    /// Override local YQdesk data directory (defaults to %LOCALAPPDATA%\YQdesk)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// Override directory/relay server URL
    #[arg(long, global = true)]
    server: Option<String>,

    /// One-time 8-character remote verification code
    #[arg(long, global = true)]
    code: Option<String>,

    /// Fixed remote access password
    #[arg(long, global = true)]
    password: Option<String>,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Local UAC helper for the bundled, pinned Windows virtual display driver.
    #[cfg(windows)]
    #[command(hide = true, name = "install-mtt-vdd")]
    InstallMttVdd {
        inf: PathBuf,
        #[arg(long)]
        check: bool,
    },
    /// List bound account devices, recent peers, and optional LAN devices
    Devices {
        /// Actively probe local subnet for YQdesk LAN peers
        #[arg(long)]
        lan: bool,
    },
    /// Run 5-point QUIC / Relay / UDP MTU network diagnostics
    Doctor,
    /// Execute a command on a remote target with bounded timeout
    Exec {
        target: String,
        cmd: String,
        /// Execution timeout in seconds (1..=300)
        #[arg(long, default_value_t = AGENT_EXEC_DEFAULT_TIMEOUT_SECS)]
        timeout: u32,
        /// Remote working directory
        #[arg(long)]
        cwd: Option<String>,
    },
    /// Open an interactive remote shell session
    Shell { target: String },
    /// Copy files or directories (`YQDIR01`) using `<target>:<path>` syntax
    Cp { src: String, dst: String },
    /// Enumerate visible top-level windows on the remote desktop
    Windows {
        target: String,
        /// Case-insensitive substring filter on window title or process name
        #[arg(long)]
        filter: Option<String>,
    },
    /// Capture a PNG screenshot from a remote monitor, window, or region
    Shot {
        target: String,
        /// Local PNG output path (defaults to yq-shot-<ts>.png)
        out: Option<PathBuf>,
        /// Capture a specific HWND via PrintWindow
        #[arg(long, conflicts_with_all = ["monitor", "region"])]
        hwnd: Option<u64>,
        /// Capture a specific 0-based monitor index
        #[arg(long, conflicts_with_all = ["hwnd", "region"])]
        monitor: Option<u8>,
        /// Capture a screen rectangle `x,y,w,h`
        #[arg(long, conflicts_with_all = ["hwnd", "monitor"])]
        region: Option<String>,
    },
    /// Inspect or drive Windows UI Automation (`IUIAutomation`) controls
    Ui {
        #[command(subcommand)]
        sub: UiSubcommand,
    },
    /// Install AI assistant SKILL.md files (Claude Code, Codex, Antigravity)
    Skill {
        #[command(subcommand)]
        sub: SkillSubcommand,
    },
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum ClickButtonArg {
    #[default]
    Left,
    Right,
    Middle,
}

impl From<ClickButtonArg> for UiMouseButton {
    fn from(v: ClickButtonArg) -> Self {
        match v {
            ClickButtonArg::Left => Self::Left,
            ClickButtonArg::Right => Self::Right,
            ClickButtonArg::Middle => Self::Middle,
        }
    }
}

#[derive(Clone, Debug, Default, Args)]
struct UiTargetArgs {
    /// Target window HWND (0 = active foreground window)
    #[arg(long, default_value_t = 0)]
    hwnd: u64,
    /// Match element by UiTree path index (e.g. `0.2.1`)
    #[arg(long)]
    node: Option<String>,
    /// Match element by exact AutomationId
    #[arg(long)]
    aid: Option<String>,
    /// Match element by case-insensitive Name substring
    #[arg(long)]
    name: Option<String>,
    /// Target client-area coordinates `x,y` relative to `--hwnd`
    #[arg(long)]
    xy: Option<String>,
    /// Background mode: use UIA patterns or PostMessageW without moving cursor
    #[arg(long)]
    bg: bool,
}

impl UiTargetArgs {
    fn to_selector(&self) -> Result<UiSelector, String> {
        let client_xy = match self.xy.as_deref() {
            Some(raw) => Some(parse_xy_arg(raw)?),
            None => None,
        };
        Ok(UiSelector {
            node_id: self.node.clone(),
            automation_id: self.aid.clone(),
            name_contains: self.name.clone(),
            client_xy,
        })
    }
}

#[derive(Debug, Subcommand)]
enum UiSubcommand {
    /// Dump bounded UIA control tree (depth <= 8, nodes <= 400)
    Tree {
        target: String,
        #[arg(long, default_value_t = 0)]
        hwnd: u64,
        #[arg(long, default_value_t = 5)]
        depth: u8,
    },
    /// Invoke a control via IUIAutomationInvokePattern
    Invoke {
        target: String,
        #[command(flatten)]
        loc: UiTargetArgs,
    },
    /// Set control value via IUIAutomationValuePattern (WM_SETTEXT fallback in --bg)
    SetValue {
        target: String,
        value: String,
        #[command(flatten)]
        loc: UiTargetArgs,
    },
    /// Focus a window or UIA control
    Focus {
        target: String,
        #[command(flatten)]
        loc: UiTargetArgs,
    },
    /// Click a UIA control or client coordinate
    Click {
        target: String,
        #[command(flatten)]
        loc: UiTargetArgs,
        #[arg(long, value_enum, default_value_t = ClickButtonArg::Left)]
        button: ClickButtonArg,
        #[arg(long)]
        double: bool,
    },
    /// Type Unicode text into a control
    Type {
        target: String,
        text: String,
        #[command(flatten)]
        loc: UiTargetArgs,
    },
    /// Send a key or key combination (e.g. `Enter`, `Ctrl+S`, `Alt+F4`)
    Key {
        target: String,
        key: String,
        #[command(flatten)]
        loc: UiTargetArgs,
    },
    /// Scroll horizontally/vertically on a control
    Scroll {
        target: String,
        #[command(flatten)]
        loc: UiTargetArgs,
        #[arg(long, allow_hyphen_values = true, default_value_t = 0)]
        dx: i32,
        #[arg(long, allow_hyphen_values = true, default_value_t = -3)]
        dy: i32,
    },
}

#[derive(Debug, Subcommand)]
enum SkillSubcommand {
    /// Write SKILL.md into Claude Code, Codex, and Antigravity skill directories
    Install {
        /// Optional home directory override
        #[arg(long)]
        home: Option<PathBuf>,
    },
}

fn format_json_error(err: &str) -> String {
    serde_json::json!({
        "ok": false,
        "error": err,
    })
    .to_string()
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let json_mode = cli.json;
    match dispatch(cli).await {
        Ok(code) => ExitCode::from((code.clamp(0, 255)) as u8),
        Err(err) => {
            if json_mode {
                let msg = if err.is_empty() {
                    "命令执行失败".to_owned()
                } else {
                    err
                };
                println!("{}", format_json_error(&msg));
            } else if !err.is_empty() {
                eprintln!("错误: {err}");
            }
            ExitCode::from(1)
        }
    }
}

async fn dispatch(cli: Cli) -> Result<i32, String> {
    #[cfg(windows)]
    if let Commands::InstallMttVdd { inf, check } = &cli.command {
        use yq_platform_windows::mtt_device;
        if *check {
            let present = mtt_device::preflight(inf)?;
            println!("MttVDD package verified, root device present={present}");
            return Ok(0);
        }
        return Ok(mtt_device::install(inf));
    }
    if let Commands::Skill {
        sub: SkillSubcommand::Install { home },
    } = &cli.command
    {
        let resolved_data = config::resolve_data_dir(cli.data_dir.as_deref());
        run_skill_install_command(Some(&resolved_data), home.as_deref(), cli.json)?;
        return Ok(0);
    }

    let ctx = CliContext::load(cli.data_dir.as_deref(), cli.server.as_deref())?;
    let auth_secret = cli.password.as_deref().or(cli.code.as_deref());

    match cli.command {
        Commands::Devices { lan } => {
            run_devices_command(&ctx, lan, cli.json).await?;
            Ok(0)
        }
        Commands::Doctor => run_doctor_command(&ctx, cli.json).await,
        Commands::Exec {
            target,
            cmd,
            timeout,
            cwd,
        } => run_exec_command(&ctx, auth_secret, &target, cmd, timeout, cwd, cli.json).await,
        Commands::Shell { target } => run_shell_command(&ctx, auth_secret, &target).await,
        Commands::Cp { src, dst } => {
            run_cp_command(&ctx, auth_secret, &src, &dst, cli.json).await?;
            Ok(0)
        }
        Commands::Windows { target, filter } => {
            run_windows_command(&ctx, auth_secret, &target, filter, cli.json).await?;
            Ok(0)
        }
        Commands::Shot {
            target,
            out,
            hwnd,
            monitor,
            region,
        } => {
            let shot_target = if let Some(h) = hwnd {
                ScreenshotTarget::Window { hwnd: h }
            } else if let Some(m) = monitor {
                ScreenshotTarget::Monitor { index: m }
            } else if let Some(r) = region {
                let (x, y, width, height) = parse_region_arg(&r)?;
                ScreenshotTarget::Region {
                    x,
                    y,
                    width,
                    height,
                }
            } else {
                ScreenshotTarget::Primary
            };
            run_shot_command(&ctx, auth_secret, &target, out, shot_target, cli.json).await?;
            Ok(0)
        }
        Commands::Ui { sub } => match sub {
            UiSubcommand::Tree {
                target,
                hwnd,
                depth,
            } => {
                run_ui_tree_command(&ctx, auth_secret, &target, hwnd, depth, cli.json).await?;
                Ok(0)
            }
            other => {
                let (target, req) = build_ui_action_req(other)?;
                run_ui_action_command(&ctx, auth_secret, &target, req, cli.json).await?;
                Ok(0)
            }
        },
        Commands::Skill { .. } => unreachable!(),
        #[cfg(windows)]
        Commands::InstallMttVdd { .. } => unreachable!(),
    }
}

fn build_ui_action_req(sub: UiSubcommand) -> Result<(String, UiActionRequest), String> {
    match sub {
        UiSubcommand::Invoke { target, loc } => Ok((
            target,
            UiActionRequest {
                hwnd: loc.hwnd,
                selector: loc.to_selector()?,
                kind: UiActionKind::Invoke,
                background: loc.bg,
            },
        )),
        UiSubcommand::SetValue { target, value, loc } => Ok((
            target,
            UiActionRequest {
                hwnd: loc.hwnd,
                selector: loc.to_selector()?,
                kind: UiActionKind::SetValue { value },
                background: loc.bg,
            },
        )),
        UiSubcommand::Focus { target, loc } => Ok((
            target,
            UiActionRequest {
                hwnd: loc.hwnd,
                selector: loc.to_selector()?,
                kind: UiActionKind::Focus,
                background: loc.bg,
            },
        )),
        UiSubcommand::Click {
            target,
            loc,
            button,
            double,
        } => Ok((
            target,
            UiActionRequest {
                hwnd: loc.hwnd,
                selector: loc.to_selector()?,
                kind: UiActionKind::Click {
                    button: button.into(),
                    double,
                },
                background: loc.bg,
            },
        )),
        UiSubcommand::Type { target, text, loc } => Ok((
            target,
            UiActionRequest {
                hwnd: loc.hwnd,
                selector: loc.to_selector()?,
                kind: UiActionKind::TypeText { text },
                background: loc.bg,
            },
        )),
        UiSubcommand::Key { target, key, loc } => Ok((
            target,
            UiActionRequest {
                hwnd: loc.hwnd,
                selector: loc.to_selector()?,
                kind: UiActionKind::Key { key },
                background: loc.bg,
            },
        )),
        UiSubcommand::Scroll {
            target,
            loc,
            dx,
            dy,
        } => Ok((
            target,
            UiActionRequest {
                hwnd: loc.hwnd,
                selector: loc.to_selector()?,
                kind: UiActionKind::Scroll { dx, dy },
                background: loc.bg,
            },
        )),
        UiSubcommand::Tree { .. } => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{CpEndpoint, parse_cp_endpoint};
    use clap::CommandFactory;
    use yq_core::skill::inspect_installed_skills_in_home;

    #[test]
    fn cli_schema_is_valid_and_parses_every_subcommand() {
        Cli::command().debug_assert();

        assert!(Cli::try_parse_from(["yq-cli", "devices", "--lan", "--json"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "yq-cli",
                "doctor",
                "--server",
                "https://desktop.homedns.net",
                "--json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "yq-cli",
                "exec",
                "123456789",
                "whoami",
                "--timeout",
                "15",
                "--json"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["yq-cli", "shell", "office-pc"]).is_ok());
        assert!(
            Cli::try_parse_from(["yq-cli", "cp", r"C:\local\dir", r"office-pc:C:\remote\dir"])
                .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "yq-cli",
                "windows",
                "office-pc",
                "--filter",
                "notepad",
                "--json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["yq-cli", "shot", "office-pc", "out.png", "--hwnd", "65538"])
                .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "yq-cli",
                "ui",
                "tree",
                "office-pc",
                "--hwnd",
                "100",
                "--json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "yq-cli",
                "ui",
                "invoke",
                "office-pc",
                "--hwnd",
                "100",
                "--node",
                "0.1",
                "--bg"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "yq-cli",
                "ui",
                "set-value",
                "office-pc",
                "hello",
                "--aid",
                "InputBox",
                "--bg"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["yq-cli", "ui", "focus", "office-pc", "--hwnd", "100"]).is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "yq-cli",
                "ui",
                "click",
                "office-pc",
                "--xy",
                "80,40",
                "--bg",
                "--json"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["yq-cli", "ui", "type", "office-pc", "你好", "--bg"]).is_ok());
        assert!(
            Cli::try_parse_from(["yq-cli", "ui", "key", "office-pc", "Ctrl+S", "--bg"]).is_ok()
        );
        assert!(
            Cli::try_parse_from(["yq-cli", "ui", "scroll", "office-pc", "--dy", "-3", "--bg"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["yq-cli", "skill", "install"]).is_ok());
    }

    #[test]
    fn cp_endpoint_parser_preserves_windows_drive_letters_as_local() {
        assert_eq!(
            parse_cp_endpoint(r"C:\Users\Alice\report.pdf"),
            CpEndpoint::Local(PathBuf::from(r"C:\Users\Alice\report.pdf"))
        );
        assert_eq!(
            parse_cp_endpoint("office-pc:C:\\Logs\\app"),
            CpEndpoint::Remote {
                target: "office-pc".into(),
                path: r"C:\Logs\app".into(),
            }
        );
        assert_eq!(
            parse_cp_endpoint("192.168.1.10:48700:C:\\temp\\a.zip"),
            CpEndpoint::Remote {
                target: "192.168.1.10:48700".into(),
                path: r"C:\temp\a.zip".into(),
            }
        );
    }

    #[test]
    fn skill_install_subcommand_writes_three_targets_into_temp_home() {
        let tmp_home = tempfile::tempdir().unwrap();
        let tmp_data = tempfile::tempdir().unwrap();
        run_skill_install_command(Some(tmp_data.path()), Some(tmp_home.path()), true)
            .expect("skill install succeeds");
        assert_eq!(
            inspect_installed_skills_in_home(tmp_home.path()),
            vec!["Claude Code", "Codex", "Antigravity"]
        );
    }

    #[test]
    fn json_error_formatter_emits_structured_error_object() {
        let rendered = format_json_error("连接超时");
        let parsed: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed["ok"], serde_json::Value::Bool(false));
        assert_eq!(
            parsed["error"],
            serde_json::Value::String("连接超时".into())
        );
    }
}
