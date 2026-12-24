//! 设置 › 安全 的界面装配（Task 11 评审 R-T11-1 的纯搬家）：设置页回调的
//! 注册、安全设置的现读、访问密码卡片的落盘步进与授权提示的信任落盘包装
//! ——原来都在 `controlled.rs`（Task 11 时随设置页一起进去，把文件顶过了
//! 2000 行的门槛），逐字搬到这里，行为不变。`build_security_hooks` 从
//! `controlled` 再导出（auth_flow 的六处调用路径不变）。
//!
//! 模块纪律与 `settings_ui` 相反：这里的函数全都拿着窗口句柄（读属性、
//! 喂状态行），是设置页与存储之间的界面装配层；纯读写的存储步进在
//! `settings_ui`，这里不重复。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use yq_core::protocol::permission;
use yq_core::settings::{CodeRefresh, PasswordStoreFile, SettingsStore, TrustedDevices};
use yq_core::transport::controlled::{
    AuthHooks, AuthorizerBoxed, ConnectRequest, Decision, PasswordVerifier, clamp_grant,
};

use crate::AppError;
use crate::controlled::TrustedFn;
use crate::settings_ui;
use crate::ui::{MainWindowHandle, TrustedDeviceItem};

/// 把可信设备名单推给设置 › 安全 的列表（Task 11）：启动、每行移除、以及
/// 提示里勾选信任落盘之后都重推一遍。任意线程可调——名单在本线程读，模
/// 型在界面线程上现建（`slint::Image` 不是 Send 的同一结论）。读失败按空
/// 列表处理并记日志：列表少一条是可见的，不会错放谁。
pub(crate) fn refresh_trusted_devices(window: &MainWindowHandle, data_dir: &Path) {
    let items = match TrustedDevices::open(data_dir) {
        Ok(trusted) => match trusted.list() {
            Ok(rows) => rows
                .into_iter()
                .map(|(key, entry)| TrustedDeviceItem {
                    key: key.into(),
                    name: entry.name.into(),
                    permission: if entry.permission == permission::CONTROL {
                        "可控制"
                    } else {
                        "只读"
                    }
                    .into(),
                })
                .collect::<Vec<TrustedDeviceItem>>(),
            Err(error) => {
                tracing::warn!(error = %error, "可信名单没有读出来，列表按空显示");
                Vec::new()
            }
        },
        Err(error) => {
            tracing::warn!(error = %error, "可信名单没有打开，列表按空显示");
            Vec::new()
        }
    };
    window.dispatch(move |ui| {
        ui.set_trusted_devices(slint::ModelRc::from(std::rc::Rc::new(
            slint::VecModel::from(items),
        )));
    });
}

/// 界面当前的安全页状态 → [`settings_ui::save_security`]（Task 11 的三档
/// 开关与换新三选的保存回调共用）：读窗口属性，落盘两个存储。失败只记日
/// 志——页面上显示的就是已保存的值，失败时下次启动回到旧值。
fn save_security_from_window(window: &MainWindowHandle) {
    let security = match window.component().upgrade() {
        Some(ui) => settings_ui::SecuritySettings {
            code: ui.get_security_auth_code(),
            prompt: ui.get_security_auth_prompt(),
            dual: ui.get_security_auth_dual(),
            refresh: if ui.get_security_refresh_never() {
                CodeRefresh::Never
            } else if ui.get_security_refresh_daily() {
                CodeRefresh::Daily
            } else {
                CodeRefresh::AfterSession
            },
        },
        None => return,
    };
    window.set_auth_summary(settings_ui::format_auth_summary(&security));
    match crate::paths::data_dir() {
        Ok(dir) => {
            let result = (|| -> Result<(), AppError> {
                let settings = SettingsStore::open(&dir)
                    .map_err(|e| AppError::Startup(format!("设置存储：{e}")))?;
                let passwords = PasswordStoreFile::open(&dir)
                    .map_err(|e| AppError::Startup(format!("访问密码存储：{e}")))?;
                settings_ui::save_security(&settings, &passwords, security)
            })();
            if let Err(error) = result {
                tracing::warn!(error = %error, "安全设置没有保存，下次启动回到旧值");
            }
        }
        Err(error) => tracing::warn!(error = %error, "数据目录不可用，安全设置没有保存"),
    }
}

/// 数据目录下现读安全设置（accept_round 与 build_ui 共用的一步）。
pub(crate) fn load_security_at(data_dir: &Path) -> Result<settings_ui::SecuritySettings, AppError> {
    let settings =
        SettingsStore::open(data_dir).map_err(|e| AppError::Startup(format!("设置存储：{e}")))?;
    let passwords = PasswordStoreFile::open(data_dir)
        .map_err(|e| AppError::Startup(format!("访问密码存储：{e}")))?;
    Ok(settings_ui::load_security(&settings, &passwords))
}

/// 从设置 › 安全的装配钩子（Task 11）：挑战档由调用方按「验证码连接」与
/// 双重验证造好（`code` 关着就是 `None`；dual 时核心把答对的证明送进提示
/// 档）；弹窗档按「免密连接或双重验证」挂。提示的闭包包一层信任落盘：复
/// 选框镜像（`trust_checked`，界面的 `trust-changed` 回调写）为真且答案
/// 允许时，把对端按实际授予的权限（核心的 [`clamp_grant`]，与阶梯同一把
/// 钳）写进持久名单——信任按节点公钥记（Review Focus 6），名字是节点 id
/// 的缩写。
pub fn build_security_hooks<F, Fut>(
    security: &settings_ui::SecuritySettings,
    trusted: TrustedFn,
    verifier: Option<Arc<dyn PasswordVerifier>>,
    store_dir: PathBuf,
    trust_checked: Arc<AtomicBool>,
    prompt: F,
) -> AuthHooks
where
    F: FnOnce(ConnectRequest) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Decision> + Send + 'static,
{
    let hook: AuthorizerBoxed = Box::new(move |request: ConnectRequest| {
        let store_dir = store_dir.clone();
        let trust_checked = Arc::clone(&trust_checked);
        // 落盘要的两样先抄出来：request 随原闭包走（信任按节点公钥记，
        // permission 存实际授予的——核心 clamp_grant 同一把钳）。EndpointId
        // 是 Copy，抄出来就是一次位拷贝。
        let remote = request.remote;
        let requested = request.requested;
        Box::pin(async move {
            let decision = prompt(request).await;
            if let Decision::Allow(wish) = &decision
                && trust_checked.load(Ordering::Relaxed)
            {
                let granted = clamp_grant(*wish, requested);
                let name = crate::controlled::short_id(&remote);
                if let Err(error) = settings_ui::trust_current(&store_dir, &remote, granted, &name)
                {
                    tracing::warn!(error = %error, "信任此设备没有写进名单");
                }
            }
            decision
        })
    });
    AuthHooks {
        trusted,
        password: verifier,
        prompt: (security.prompt || security.dual).then_some(hook),
    }
}

/// 注册设置页的回调（Task 11 在 `build_ui` 里的那一段，评审 R-T11-1 搬进
/// 本模块；都在界面线程上跑；小 JSON 的读改写与限流快照的落盘同一形态）：
/// 本机别名与网络两行是 Task 10 的行接上落盘，局域网发现开关是 Task 12
/// 的，安全页的三档开关、换新三选、访问密码与可信名单的移除走 settings_ui
/// 的装配。保存失败只记日志：页面上显示的就是已保存的值，失败时下次启动
/// 回到旧值（访问密码的失败走它自己的状态行，见 change-password）。
///
/// `#[doc(hidden)] pub` 是测试缝（本 crate 对测试缝的既有形状）：无头测
/// 试驱动真注册路径，不另造一条平行装配。`runtime` 只为「修改」的派生
/// （评审 S-T11-1）：Argon2id 不在界面线程上跑。
#[doc(hidden)]
pub fn register_settings_callbacks(window: &MainWindowHandle, runtime: &tokio::runtime::Handle) {
    register_settings_callbacks_with_reload(window, runtime, None);
}

pub(crate) fn register_settings_callbacks_with_reload(
    window: &MainWindowHandle,
    runtime: &tokio::runtime::Handle,
    presence_reload: Option<tokio::sync::watch::Sender<u64>>,
) {
    let alias_window = window.clone();
    let alias_reload = presence_reload.clone();
    window.on_save_alias(move || {
        if let Some(ui) = alias_window.component().upgrade() {
            let alias = ui.get_machine_alias().to_string();
            match crate::paths::data_dir() {
                Ok(dir) => match SettingsStore::open(&dir) {
                    Ok(store) => {
                        if let Err(error) = settings_ui::save_alias(&store, &alias) {
                            tracing::warn!(error = %error, "别名没有保存");
                        } else {
                            alias_window.set_alias_status("设备别名已保存".into());
                            if let Some(tx) = &alias_reload {
                                tx.send_modify(|n| *n = n.wrapping_add(1));
                            }
                        }
                    }
                    Err(error) => tracing::warn!(error = %error, "设置存储打不开，别名没有保存"),
                },
                Err(error) => tracing::warn!(error = %error, "数据目录不可用，别名没有保存"),
            }
        }
    });
    let network_window = window.clone();
    let network_reload = presence_reload;
    window.on_save_network(move || {
        if let Some(ui) = network_window.component().upgrade() {
            let server_url = ui.get_server_url().to_string();
            let trimmed = server_url.trim();
            let registration_code = ui.get_registration_code().to_string();
            if !trimmed.is_empty()
                && ((!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
                    || yq_core::directory::HttpDirectory::new(trimmed, &registration_code).is_err())
            {
                network_window.set_network_status(
                    "服务器地址格式无效：请填写 http:// 或 https:// 开头的完整地址（例如 http://107.172.127.175:8710）"
                        .into(),
                    "error",
                );
                return;
            }
            match crate::paths::data_dir() {
                Ok(dir) => match SettingsStore::open(&dir) {
                    Ok(store) => {
                        // 注册码只进 settings.json（低值机密，裁决 R-2A-4），
                        // 不进日志。
                        if let Err(error) =
                            settings_ui::save_network(&store, trimmed, &registration_code)
                        {
                            tracing::warn!(error = %error, "网络设置没有保存");
                            network_window
                                .set_network_status(format!("保存网络设置失败：{error}"), "error");
                        } else {
                            if trimmed.is_empty() {
                                network_window.set_network_status(
                                    "已清除服务器配置，当前使用局域网直连或连接票据".into(),
                                    "info",
                                );
                            } else {
                                network_window.set_network_status(
                                    "已保存配置，正在连接服务器验证注册…".into(),
                                    "info",
                                );
                                network_window
                                    .set_footer_status("正在连接目录服务器…".into(), false);
                            }
                            if let Some(tx) = &network_reload {
                                tx.send_modify(|n| *n = n.wrapping_add(1));
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "设置存储打不开，网络设置没有保存");
                        network_window
                            .set_network_status(format!("设置存储打不开：{error}"), "error");
                    }
                },
                Err(error) => {
                    tracing::warn!(error = %error, "数据目录不可用，网络设置没有保存");
                    network_window.set_network_status(format!("数据目录不可用：{error}"), "error");
                }
            }
        }
    });
    let mode_window = window.clone();
    window.on_security_mode_changed(move || save_security_from_window(&mode_window));
    // Task 12：局域网发现开关——落盘 settings.json 的 lan_discovery。宣告
    // 任务每次醒来现读这个值（2 s 轮询）：开着即宣告，关掉即 unregister；
    // 状态行也由宣告任务喂（那里知道宣告是否真的成功）。保存失败只记日志：
    // 页面显示的是已保存的值，失败时下次启动回到旧值（与 Task 11 的语义
    // 同一口径）。
    let lan_window = window.clone();
    window.on_lan_discovery_changed(move || {
        if let Some(ui) = lan_window.component().upgrade() {
            let enabled = ui.get_lan_discovery();
            match crate::paths::data_dir() {
                Ok(dir) => match SettingsStore::open(&dir) {
                    Ok(store) => {
                        if let Err(error) = settings_ui::save_lan_discovery(&store, enabled) {
                            tracing::warn!(error = %error, "局域网发现开关没有保存");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "设置存储打不开，局域网发现开关没有保存")
                    }
                },
                Err(error) => {
                    tracing::warn!(error = %error, "数据目录不可用，局域网发现开关没有保存")
                }
            }
        }
    });
    let refresh_window = window.clone();
    window.on_security_refresh_selected(move |index: i32| {
        if let Some(ui) = refresh_window.component().upgrade() {
            // 三选一：把勾钉在被选的那格上（点在已选格上视为保持——CheckBox
            // 的 toggled 在取消勾选时也发，这里钉回去）。
            ui.set_security_refresh_never(index == 0);
            ui.set_security_refresh_daily(index == 1);
            ui.set_security_refresh_after(index == 2);
        }
        save_security_from_window(&refresh_window);
    });
    let password_window = window.clone();
    let password_runtime = runtime.clone();
    window.on_change_password(move || {
        if let Some(ui) = password_window.component().upgrade() {
            let first = ui.get_new_password().to_string();
            let again = ui.get_new_password_again().to_string();
            if first.is_empty() {
                ui.set_password_status("先输入新密码".into());
                return;
            }
            if first != again {
                ui.set_password_status("两遍输入不一致".into());
                return;
            }
            // Argon2id 的派生不上界面线程（评审 S-T11-1）：一次派生在慢机
            // 器的 debug 构建要上秒，点一下「修改」不能冻住整个窗口。空与
            // 两遍一致的检查留在回调里（纯读属性），整条落盘（含 data_dir
            // 的解析）进 spawn_blocking；结果经句柄回投——set_password_status
            // 与清输入都派发回界面线程。
            let status_window = password_window.clone();
            password_runtime.spawn_blocking(move || match crate::paths::data_dir() {
                Ok(dir) => match settings_ui::set_fixed_password(&dir, &first) {
                    Ok(()) => {
                        // 修改成功：清输入，状态行说明（限流的成功记录此刻
                        // 无从谈起——成功一直整条移除；失败计数刻意不动，
                        // 改密码不解救锁定中的来源）。状态行走句柄的派发，
                        // 清输入走一次显式派发（两条都回界面线程）。
                        status_window.set_password_status("访问密码已更新".into());
                        status_window.dispatch(move |ui| {
                            ui.set_new_password(String::new().into());
                            ui.set_new_password_again(String::new().into());
                        });
                    }
                    Err(error) => match settings_ui::password_error_hint(&error) {
                        // TooShort 翻成那行说明（R-2A-6 的界面半边）。
                        Some(hint) => status_window.set_password_status(hint.into()),
                        None => {
                            status_window.set_password_status(format!("访问密码没有更新：{error}"))
                        }
                    },
                },
                Err(error) => {
                    status_window.set_password_status(format!("数据目录不可用：{error}"));
                }
            });
        }
    });
    let generate_window = window.clone();
    window.on_generate_password(move || {
        if let Some(ui) = generate_window.component().upgrade() {
            match settings_ui::generate_fixed_password() {
                Ok(password) => {
                    // 两遍都填好：两遍一致，「修改」就地可用。
                    ui.set_new_password(password.clone().into());
                    ui.set_new_password_again(password.into());
                    ui.set_password_status(String::new().into());
                }
                Err(error) => ui.set_password_status(format!("生成失败：{error}").into()),
            }
        }
    });
    let untrust_window = window.clone();
    window.on_untrust_device(move |key: slint::SharedString| {
        let key = key.to_string();
        match crate::paths::data_dir() {
            Ok(dir) => {
                if let Err(error) = settings_ui::untrust(&dir, &key) {
                    tracing::warn!(error = %error, "移除可信设备失败");
                }
                refresh_trusted_devices(&untrust_window, &dir);
            }
            Err(error) => tracing::warn!(error = %error, "数据目录不可用，移除可信设备失败"),
        }
    });
}
