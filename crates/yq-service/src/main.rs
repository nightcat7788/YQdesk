//! `yq-service.exe` — Windows `SYSTEM` unattended remote-control service binary.
//!
//! Subcommands:
//! - `install [--seed-from <user_dir>] [--data-dir <dir>] [--owner-sid <SID>]`
//! - `uninstall [--data-dir <dir>]`
//! - `start`
//! - `stop [--data-dir <dir>]`
//! - `sync-config --seed-from <user_dir> [--data-dir <dir>] [--owner-sid <SID>]`
//! - `upgrade-binaries` (installer only, service already stopped)
//! - `status [--data-dir <dir>]`
//! - `--service [--data-dir <dir>]` (Session 0 SCM dispatcher)
//! - `--agent --data-dir <dir> [--session-id <id>] [--stop-event <name>]`
//!   (console-session `SYSTEM` worker reusing `yq-ffi` directly)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod acl;
mod gnb_runner;
mod scm;
mod supervisor;

use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Install {
        seed_from: Option<PathBuf>,
        data_dir: Option<PathBuf>,
        owner_sid: Option<String>,
    },
    Uninstall {
        data_dir: Option<PathBuf>,
    },
    Start,
    Stop {
        data_dir: Option<PathBuf>,
    },
    SyncConfig {
        seed_from: PathBuf,
        data_dir: Option<PathBuf>,
        owner_sid: Option<String>,
    },
    UpgradeBinaries,
    Status {
        data_dir: Option<PathBuf>,
    },
    Service {
        data_dir: Option<PathBuf>,
    },
    Agent {
        data_dir: PathBuf,
        session_id: u32,
        stop_event: Option<String>,
    },
}

fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Action, String> {
    let items: Vec<String> = args.into_iter().collect();
    let Some(cmd) = items.first().map(String::as_str) else {
        return Err("缺少子命令（支持 install / uninstall / start / stop / sync-config / upgrade-binaries / status / --service / --agent）".to_owned());
    };

    let mut seed_from: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut owner_sid: Option<String> = None;
    let mut session_id: Option<u32> = None;
    let mut stop_event: Option<String> = None;

    let mut idx = 1usize;
    while idx < items.len() {
        match items[idx].as_str() {
            "--seed-from" => {
                idx += 1;
                let val = items
                    .get(idx)
                    .ok_or_else(|| "--seed-from 缺少目录参数".to_owned())?;
                seed_from = Some(PathBuf::from(val));
            }
            "--data-dir" => {
                idx += 1;
                let val = items
                    .get(idx)
                    .ok_or_else(|| "--data-dir 缺少目录参数".to_owned())?;
                data_dir = Some(PathBuf::from(val));
            }
            "--owner-sid" => {
                idx += 1;
                let val = items
                    .get(idx)
                    .ok_or_else(|| "--owner-sid 缺少 SID 参数".to_owned())?;
                let validated = acl::validate_sid(val)?;
                owner_sid = Some(validated.to_owned());
            }
            "--session-id" => {
                idx += 1;
                let val = items
                    .get(idx)
                    .ok_or_else(|| "--session-id 缺少数值参数".to_owned())?;
                session_id = Some(
                    val.parse::<u32>()
                        .map_err(|_| format!("无效的 --session-id：{val}"))?,
                );
            }
            "--stop-event" => {
                idx += 1;
                let val = items
                    .get(idx)
                    .ok_or_else(|| "--stop-event 缺少事件名称".to_owned())?;
                stop_event = Some(val.clone());
            }
            other => {
                return Err(format!("未知参数：{other}"));
            }
        }
        idx += 1;
    }

    match cmd {
        "install" => Ok(Action::Install {
            seed_from,
            data_dir,
            owner_sid,
        }),
        "uninstall" => Ok(Action::Uninstall { data_dir }),
        "start" => Ok(Action::Start),
        "stop" => Ok(Action::Stop { data_dir }),
        // Older clients call `sync --seed-from`. Never infer an upgrade
        // from a missing or empty configuration source.
        "sync" | "sync-config" => Ok(Action::SyncConfig {
            seed_from: seed_from
                .filter(|p| !p.as_os_str().is_empty())
                .ok_or_else(|| "同步配置需要 --seed-from <用户目录>".to_owned())?,
            data_dir,
            owner_sid,
        }),
        "upgrade-binaries" if items.len() == 1 => Ok(Action::UpgradeBinaries),
        "upgrade-binaries" => Err("升级服务程序不接受附加参数".to_owned()),
        "status" => Ok(Action::Status { data_dir }),
        "--service" => Ok(Action::Service { data_dir }),
        "--agent" => {
            let root = data_dir.unwrap_or_else(yq_ffi::program_data_root);
            Ok(Action::Agent {
                data_dir: root,
                session_id: session_id.unwrap_or_else(current_console_session_id),
                stop_event,
            })
        }
        other => Err(format!("未知子命令：{other}")),
    }
}

fn current_console_session_id() -> u32 {
    #[cfg(windows)]
    {
        use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
        let sid = unsafe { WTSGetActiveConsoleSessionId() };
        if sid == 0xFFFF_FFFF { 0 } else { sid }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .try_init();
}

fn run(action: Action) -> Result<(), String> {
    let exe_path =
        std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径：{e}"))?;

    match action {
        Action::Install {
            seed_from,
            data_dir,
            owner_sid,
        } => {
            let custom = data_dir.is_some();
            let root = data_dir.unwrap_or_else(yq_ffi::program_data_root);
            scm::install_service(
                &exe_path,
                &root,
                seed_from.as_deref(),
                owner_sid.as_deref(),
                custom,
            )
        }
        Action::Uninstall { data_dir } => {
            let root = data_dir.unwrap_or_else(yq_ffi::program_data_root);
            scm::uninstall_service(&root)
        }
        Action::Start => scm::start_service(),
        Action::Stop { data_dir } => {
            let root = data_dir.unwrap_or_else(yq_ffi::program_data_root);
            scm::stop_service(&root)
        }
        Action::SyncConfig {
            seed_from,
            data_dir,
            owner_sid,
        } => {
            let root = data_dir.unwrap_or_else(yq_ffi::program_data_root);
            scm::sync_service_config(&root, &seed_from, owner_sid.as_deref())
        }
        Action::UpgradeBinaries => scm::upgrade_service_binaries(&exe_path),
        Action::Status { data_dir } => {
            let root = data_dir.unwrap_or_else(yq_ffi::program_data_root);
            scm::print_status(&root)
        }
        Action::Service { data_dir } => {
            let root = data_dir.unwrap_or_else(yq_ffi::program_data_root);
            scm::run_scm_service(exe_path, root)
        }
        Action::Agent {
            data_dir,
            session_id,
            stop_event,
        } => {
            #[cfg(windows)]
            {
                let _ = yq_platform_windows::dpi::enable_per_monitor_v2();
            }
            let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
            #[cfg(windows)]
            if let Some(ev_name) = stop_event {
                supervisor::spawn_agent_stop_event_watcher(ev_name, shutdown_tx);
            }
            #[cfg(not(windows))]
            let _ = (stop_event, shutdown_tx);

            yq_ffi::run_headless_service_agent(data_dir, session_id, shutdown_rx)
        }
    }
}

fn main() {
    init_tracing();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let action = match parse_args(args) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("yq-service: {err}");
            std::process::exit(2);
        }
    };
    if let Err(err) = run(action) {
        tracing::error!(error = %err, "yq-service failed");
        eprintln!("yq-service: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn parse_args_covers_all_service_subcommands() {
        assert_eq!(
            parse_args(s(&["install", "--seed-from", r"C:\Users\A\YQdesk"])).unwrap(),
            Action::Install {
                seed_from: Some(PathBuf::from(r"C:\Users\A\YQdesk")),
                data_dir: None,
                owner_sid: None,
            }
        );
        assert_eq!(
            parse_args(s(&[
                "install",
                "--seed-from",
                r"C:\Users\A\YQdesk",
                "--owner-sid",
                "S-1-5-21-11-22-33-1001"
            ]))
            .unwrap(),
            Action::Install {
                seed_from: Some(PathBuf::from(r"C:\Users\A\YQdesk")),
                data_dir: None,
                owner_sid: Some("S-1-5-21-11-22-33-1001".to_owned()),
            }
        );
        assert_eq!(
            parse_args(s(&["sync", "--seed-from", r"C:\Seed"])).unwrap(),
            Action::SyncConfig {
                seed_from: PathBuf::from(r"C:\Seed"),
                data_dir: None,
                owner_sid: None,
            }
        );
        assert!(parse_args(s(&["install", "--owner-sid", "bad-sid"])).is_err());
        assert_eq!(parse_args(s(&["start"])).unwrap(), Action::Start);
        assert_eq!(
            parse_args(s(&["stop"])).unwrap(),
            Action::Stop { data_dir: None }
        );
        assert_eq!(
            parse_args(s(&["uninstall"])).unwrap(),
            Action::Uninstall { data_dir: None }
        );
        assert_eq!(
            parse_args(s(&["status"])).unwrap(),
            Action::Status { data_dir: None }
        );
        assert_eq!(
            parse_args(s(&["--service"])).unwrap(),
            Action::Service { data_dir: None }
        );
        assert_eq!(
            parse_args(s(&[
                "--agent",
                "--data-dir",
                r"C:\ProgramData\YQdesk",
                "--session-id",
                "3",
                "--stop-event",
                "Global\\Ev1",
            ]))
            .unwrap(),
            Action::Agent {
                data_dir: PathBuf::from(r"C:\ProgramData\YQdesk"),
                session_id: 3,
                stop_event: Some("Global\\Ev1".to_owned()),
            }
        );
        assert!(parse_args(Vec::<String>::new()).is_err());
        assert!(parse_args(s(&["unknown"])).is_err());
        assert!(parse_args(s(&["install", "--seed-from"])).is_err());
    }

    #[test]
    fn settings_sync_and_binary_upgrade_are_disjoint() {
        for verb in ["sync-config", "sync"] {
            assert_eq!(
                parse_args(s(&[
                    verb,
                    "--seed-from",
                    r"C:\Old portable",
                    "--owner-sid",
                    "S-1-5-21-11-22-33-1001",
                ]))
                .unwrap(),
                Action::SyncConfig {
                    seed_from: PathBuf::from(r"C:\Old portable"),
                    data_dir: None,
                    owner_sid: Some("S-1-5-21-11-22-33-1001".to_owned()),
                }
            );
            assert!(parse_args(s(&[verb])).is_err());
            assert!(parse_args(s(&[verb, "--seed-from", ""])).is_err());
        }
        assert_eq!(
            parse_args(s(&["upgrade-binaries"])).unwrap(),
            Action::UpgradeBinaries
        );
        assert!(parse_args(s(&["upgrade-binaries", "--seed-from", r"C:\Seed"])).is_err());
        assert!(parse_args(s(&["upgrade-binaries", "--data-dir", r"C:\Data"])).is_err());
        assert!(parse_args(s(&["upgrade-binaries", "--owner-sid", "S-1-5-18"])).is_err());
    }
}
