//! 15-minute revocable read-only screen share FFI host (`share_create` /
//! `share_revoke`), driving `POST /api/v1/share` and `POST /api/v1/share/revoke`
//! signed with the local device's Ed25519 identity.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use iroh::SecretKey;
use yq_core::directory::{
    CreateShareRequest, Directory, DirectoryError, HttpDirectory, RevokeShareRequest,
};
use yq_core::settings::{AccountSessionStore, SettingsStore};

use crate::auth_store::FfiAuthState;
use crate::state::{AppState, current_platform, unix_ms_now};

/// Friendly guidance shown when the user clicks share before configuring a directory server.
pub const MISSING_SERVER_URL_MSG: &str = "请先在设置 › 网络配置目录服务器地址";

const DEFAULT_TTL_SECS: u32 = 900;
const MAX_TTL_SECS: u32 = 3_600;

// Do not send a viewing code to a public directory, including older servers.
fn local_preview_url(raw: &str) -> bool {
    let Some(rest) = raw.trim_end_matches('/').strip_prefix("http://127.0.0.1") else {
        return false;
    };
    rest.is_empty()
        || rest.strip_prefix(':').is_some_and(|port| {
            port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|n| n != 0)
        })
}

pub struct ShareHost {
    runtime: tokio::runtime::Handle,
    data_dir: PathBuf,
    secret_key: SecretKey,
    auth_state: Arc<FfiAuthState>,
    state: Arc<AppState>,
    busy: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

struct ShareBusyGuard {
    flag: Arc<AtomicBool>,
    state: Arc<AppState>,
    generation: Arc<AtomicU64>,
    expected_gen: u64,
}

impl Drop for ShareBusyGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
        if self.generation.load(Ordering::Acquire) == self.expected_gen {
            self.state.update(|s| s.share.busy = false);
        }
    }
}

impl ShareHost {
    pub(crate) fn new(
        runtime: tokio::runtime::Handle,
        data_dir: PathBuf,
        secret_key: SecretKey,
        auth_state: Arc<FfiAuthState>,
        state: Arc<AppState>,
    ) -> Self {
        Self {
            runtime,
            data_dir,
            secret_key,
            auth_state,
            state,
            busy: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    fn set_error(&self, message: impl Into<String>) -> Result<String, String> {
        let msg = message.into();
        self.state.update(|s| {
            s.share.active = false;
            s.share.busy = false;
            s.share.share_id.clear();
            s.share.share_url.clear();
            s.share.expires_unix_ms = 0;
            s.share.status_message = msg.clone();
            s.share.status_kind = "error".to_owned();
        });
        Err(msg)
    }

    /// Creates a time-limited read-only web viewing link (`{"op":"share_create","ttlSecs":900}`).
    pub fn create_share(&self, ttl_secs: u32) -> Result<String, String> {
        let (allow_remote, state_url, state_reg, device_name, state_code) = {
            let guard = self.state.lock();
            (
                guard.allow_remote,
                guard.server_url.trim().to_owned(),
                guard.registration_code.trim().to_owned(),
                guard.device_name.trim().to_owned(),
                guard.device_code.trim().to_owned(),
            )
        };

        let disk_settings = SettingsStore::open(&self.data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();
        let server_url = if state_url.is_empty() {
            disk_settings.server_url.trim().to_owned()
        } else {
            state_url
        };
        let reg_code = if state_reg.is_empty() {
            disk_settings.registration_code.trim().to_owned()
        } else {
            state_reg
        };

        if server_url.is_empty() {
            return self.set_error(MISSING_SERVER_URL_MSG);
        }
        if !server_url.starts_with("http://") && !server_url.starts_with("https://") {
            return self.set_error("目录服务器地址格式无效，请检查设置 › 网络");
        }
        if !allow_remote {
            return self.set_error("请先开启“允许远程协助”后再生成分享链接");
        }

        if !local_preview_url(&server_url) {
            return self.set_error("网页只读预览仅限本机。请对方在 YQdesk 客户端选择仅观看模式。");
        }
        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("正在生成分享链接，请稍候".to_owned());
        }

        let epoch = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let prev_share_id = {
            let mut s = self.state.lock();
            let prev = std::mem::take(&mut s.share.share_id);
            s.share.busy = true;
            s.share.status_message = "正在生成 15 分钟只读分享链接…".to_owned();
            s.share.status_kind = "info".to_owned();
            prev
        };

        let busy_guard = ShareBusyGuard {
            flag: Arc::clone(&self.busy),
            state: Arc::clone(&self.state),
            generation: Arc::clone(&self.generation),
            expected_gen: epoch,
        };

        let effective_ttl = if ttl_secs == 0 {
            DEFAULT_TTL_SECS
        } else {
            ttl_secs.min(MAX_TTL_SECS)
        };
        let temp_code = if state_code.is_empty() {
            self.auth_state.current_code()
        } else {
            state_code
        };

        let data_dir = self.data_dir.clone();
        let secret_key = self.secret_key.clone();
        let state = Arc::clone(&self.state);
        let generation = Arc::clone(&self.generation);
        let rt_for_timer = self.runtime.clone();

        self.runtime.spawn(async move {
            let _guard = busy_guard;

            let account_token = AccountSessionStore::open(&data_dir)
                .and_then(|s| s.load())
                .ok()
                .filter(|sess| sess.is_logged_in())
                .map(|sess| sess.session_token);

            let base_url = server_url.trim_end_matches('/').to_owned();
            let dir = match HttpDirectory::new(&base_url, &reg_code) {
                Ok(d) => d.with_optional_account_token(account_token),
                Err(err) => {
                    if generation.load(Ordering::Acquire) == epoch {
                        state.update(|s| {
                            s.share.active = false;
                            s.share.share_url.clear();
                            s.share.expires_unix_ms = 0;
                            s.share.status_message = format!("初始化目录客户端失败：{err}");
                            s.share.status_kind = "error".to_owned();
                        });
                    }
                    return;
                }
            };

            if !prev_share_id.is_empty() {
                let _ = dir
                    .revoke_share(
                        &secret_key,
                        &RevokeShareRequest {
                            share_id: prev_share_id,
                        },
                    )
                    .await;
            }

            let req = CreateShareRequest {
                ttl_secs: effective_ttl,
                temp_code,
                device_name: device_name.clone(),
            };

            let mut result = dir.create_share(&secret_key, &req).await;
            if matches!(result, Err(DirectoryError::Status(401))) {
                // Auto-register once in case the background presence loop hasn't
                // completed its initial challenge-register round yet.
                if dir
                    .register(&secret_key, &device_name, current_platform(), &reg_code)
                    .await
                    .is_ok()
                {
                    result = dir.create_share(&secret_key, &req).await;
                }
            }

            if generation.load(Ordering::Acquire) != epoch {
                // User already revoked or started a newer request; clean up orphan share.
                if let Ok(reply) = result {
                    let _ = dir
                        .revoke_share(
                            &secret_key,
                            &RevokeShareRequest {
                                share_id: reply.share_id,
                            },
                        )
                        .await;
                }
                return;
            }

            match result {
                Ok(reply) => {
                    let share_url = if reply.share_path.starts_with('/') {
                        format!("{base_url}{}", reply.share_path)
                    } else {
                        format!("{base_url}/{}", reply.share_path)
                    };
                    let expires_unix_ms = reply.expires_unix_ms;
                    state.update(|s| {
                        s.share.active = true;
                        s.share.busy = false;
                        s.share.share_id = reply.share_id;
                        s.share.share_url = share_url;
                        s.share.expires_unix_ms = expires_unix_ms;
                        s.share.status_message = "15 分钟只读观看链接已生成".to_owned();
                        s.share.status_kind = "ok".to_owned();
                    });

                    let wait_ms = expires_unix_ms.saturating_sub(unix_ms_now());
                    let timer_state = Arc::clone(&state);
                    let timer_gen = Arc::clone(&generation);
                    rt_for_timer.spawn(async move {
                        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                        if timer_gen.load(Ordering::Acquire) == epoch {
                            timer_state.update(|s| {
                                s.share.active = false;
                                s.share.busy = false;
                                s.share.share_id.clear();
                                s.share.share_url.clear();
                                s.share.expires_unix_ms = 0;
                                s.share.status_message = "15 分钟分享链接已到期自动关闭".to_owned();
                                s.share.status_kind = "info".to_owned();
                            });
                        }
                    });
                }
                Err(err) => {
                    let msg = map_share_error(err);
                    state.update(|s| {
                        s.share.active = false;
                        s.share.busy = false;
                        s.share.share_id.clear();
                        s.share.share_url.clear();
                        s.share.expires_unix_ms = 0;
                        s.share.status_message = msg;
                        s.share.status_kind = "error".to_owned();
                    });
                }
            }
        });

        Ok("正在生成分享观看链接…".to_owned())
    }

    /// Revokes the active share link immediately (`{"op":"share_revoke"}`).
    pub fn revoke_share(&self) -> Result<String, String> {
        self.revoke_with_status("已撤回分享观看链接");
        Ok("已撤回分享观看链接".to_owned())
    }

    /// Silently revokes any active share when remote assistance is disabled or shut down.
    pub fn revoke_if_active(&self) {
        let is_active = {
            let s = self.state.lock();
            s.share.active || s.share.busy || !s.share.share_id.is_empty()
        };
        if is_active {
            self.revoke_with_status("已关闭远程协助，分享链接已同步撤回");
        }
    }

    fn revoke_with_status(&self, status_msg: &str) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.busy.store(false, Ordering::Release);

        let (prev_id, server_url, reg_code) = {
            let mut s = self.state.lock();
            let id = std::mem::take(&mut s.share.share_id);
            s.share.active = false;
            s.share.busy = false;
            s.share.share_url.clear();
            s.share.expires_unix_ms = 0;
            s.share.status_message = status_msg.to_owned();
            s.share.status_kind = "info".to_owned();
            (
                id,
                s.server_url.trim().to_owned(),
                s.registration_code.trim().to_owned(),
            )
        };

        if !prev_id.is_empty() && !server_url.is_empty() {
            let secret_key = self.secret_key.clone();
            self.runtime.spawn(async move {
                if let Ok(dir) = HttpDirectory::new(server_url.trim_end_matches('/'), &reg_code) {
                    let _ = dir
                        .revoke_share(&secret_key, &RevokeShareRequest { share_id: prev_id })
                        .await;
                }
            });
        }
    }
}

fn map_share_error(err: DirectoryError) -> String {
    match err {
        DirectoryError::Status(401) => {
            "设备尚未在目录服务器完成注册验签，请检查注册码或登录账号".to_owned()
        }
        DirectoryError::Status(400) => "分享参数无效（有效期需在 1~3600 秒内）".to_owned(),
        DirectoryError::Status(501) | DirectoryError::Status(404) => {
            "当前目录服务器版本暂不支持限时网页分享，请升级 yq-server".to_owned()
        }
        DirectoryError::Http(_) | DirectoryError::Config(_) => {
            "无法连接目录服务器，请检查服务器地址与网络连接".to_owned()
        }
        other => format!("生成分享链接失败：{other}"),
    }
}

#[cfg(test)]
mod preview_tests {
    #[test]
    fn public_directories_never_receive_preview_codes() {
        assert!(super::local_preview_url("http://127.0.0.1:8710/"));
        for url in [
            "https://directory.example",
            "http://127.0.0.1.example",
            "http://127.0.0.1:8710@example",
            "http://10.199.0.1:8710",
            "http://127.0.0.1:0",
        ] {
            assert!(!super::local_preview_url(url));
        }
    }
}
