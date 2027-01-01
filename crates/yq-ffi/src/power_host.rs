//! Windows host only. Power actions are never run through a shell or forwarded.

use yq_core::protocol::{ControlMessage, PowerAction, permission};

pub(super) async fn request(
    granted: u8,
    opted_in: bool,
    scheduled: &mut bool,
    action: PowerAction,
    submit: impl AsyncFnOnce(PowerAction) -> Result<(), String>,
) -> ControlMessage {
    let error = if granted != permission::CONTROL || !opted_in {
        Some("需要已授权的桌面控制会话".to_owned())
    } else if *scheduled {
        Some("本次会话已提交电源操作，请勿重复操作".to_owned())
    } else {
        let result = submit(action).await;
        *scheduled = result.is_ok();
        result.err()
    };
    ControlMessage::PowerResult { action, error }
}

pub(super) async fn schedule(action: PowerAction) -> Result<(), String> {
    use windows::Win32::Security::{ImpersonateSelf, RevertToSelf, SecurityImpersonation};

    // A fresh short-lived thread keeps the effective token off the process and
    // off shared runtime workers, even if the Windows call fails.
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("yq-power".into())
        .spawn(move || {
            if tx.is_closed() {
                return;
            }
            let result = unsafe { ImpersonateSelf(SecurityImpersonation) }.and_then(|_| {
                let result = schedule_windows(action);
                let _ = unsafe { RevertToSelf() };
                result
            });
            let _ = tx.send(result);
        })
        .map_err(|_| "无法启动电源操作任务".to_owned())?;
    rx.await
        .map_err(|_| "无法确认操作结果，请查看远端屏幕".to_owned())?
        .map_err(|err| {
            format!(
                "Windows 未接受请求，请检查关机权限或待执行的操作（{}）",
                err.code()
            )
        })
}

fn schedule_windows(action: PowerAction) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_NOT_ALL_ASSIGNED, GetLastError, HANDLE, LUID,
    };
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
    };
    use windows::Win32::System::Shutdown::{
        InitiateSystemShutdownExW, SHTDN_REASON_FLAG_PLANNED, SHTDN_REASON_MAJOR_APPLICATION,
    };
    use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    use windows::core::{PCWSTR, w};

    // Only enable a right that the local user already has on the thread token.
    // AdjustTokenPrivileges can return success while declining the privilege.
    let mut luid = LUID::default();
    let mut token = HANDLE::default();
    unsafe {
        LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &mut luid)?;
        OpenThreadToken(
            GetCurrentThread(),
            TOKEN_ADJUST_PRIVILEGES,
            false,
            &mut token,
        )?;
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let adjusted = AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None);
        let last = GetLastError();
        let _ = CloseHandle(token);
        adjusted?;
        if last == ERROR_NOT_ALL_ASSIGNED {
            return Err(last.to_hresult().into());
        }
    }
    let message = match action {
        PowerAction::Restart => {
            w!("YQdesk 请求重启本机。请保存工作。取消请在倒计时结束前运行 shutdown /a。")
        }
        PowerAction::Shutdown => {
            w!("YQdesk 请求关闭本机。请保存工作。取消请在倒计时结束前运行 shutdown /a。")
        }
    };
    // NULL targets only this computer. Leave unsaved applications a veto.
    unsafe {
        InitiateSystemShutdownExW(
            PCWSTR::null(),
            message,
            30,
            false,
            action == PowerAction::Restart,
            SHTDN_REASON_MAJOR_APPLICATION | SHTDN_REASON_FLAG_PLANNED,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn power_requires_control_and_opt_in_and_never_executes_twice() {
        let mut scheduled = false;
        let mut calls = Vec::new();
        let mut submit = async |action| {
            calls.push(action);
            Ok(())
        };
        for (grant, features) in [(permission::VIEW, true), (permission::CONTROL, false)] {
            let result = request(
                grant,
                features,
                &mut scheduled,
                PowerAction::Shutdown,
                &mut submit,
            )
            .await;
            assert!(matches!(
                result,
                ControlMessage::PowerResult { error: Some(_), .. }
            ));
        }
        let action = PowerAction::Restart;
        let accepted = request(
            permission::CONTROL,
            true,
            &mut scheduled,
            action,
            &mut submit,
        )
        .await;
        assert_eq!(
            accepted,
            ControlMessage::PowerResult {
                action,
                error: None
            }
        );
        let duplicate = request(
            permission::CONTROL,
            true,
            &mut scheduled,
            PowerAction::Shutdown,
            &mut submit,
        )
        .await;
        assert!(matches!(
            duplicate,
            ControlMessage::PowerResult { error: Some(_), .. }
        ));
        assert_eq!(calls, [PowerAction::Restart]);
    }

    #[tokio::test]
    async fn rejected_power_request_reports_error_without_claiming_success() {
        let mut scheduled = false;
        let action = PowerAction::Shutdown;
        let result = request(
            permission::CONTROL,
            true,
            &mut scheduled,
            action,
            async |_| Err("系统拒绝".to_owned()),
        )
        .await;
        assert_eq!(
            result,
            ControlMessage::PowerResult {
                action,
                error: Some("系统拒绝".to_owned())
            }
        );
        assert!(!scheduled);
    }
}
