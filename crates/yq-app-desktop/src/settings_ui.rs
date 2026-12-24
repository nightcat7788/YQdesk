//! 设置与目录（计划 Task 10）：本机别名与网络分区的读写装配、目录客户端
//! 的句柄、以及把「本机注册 + 在线心跳 + 设备列表」跑起来的 presence 循环
//! 与 connect 分发里可测的目录解析芯。
//!
//! 纪律：注册码是低值机密（settings.json 明文存的那个，裁决 R-2A-4）——
//! 只随挑战请求发往自建服务器、只经 `SettingsStore` 落盘，不进日志、不进
//! `Debug`、不走命令行。没有配置服务器地址就没有目录（裁决 R-2A-2）：装
//! 配函数对空 `server_url` 返回 `None`，设备列表保持只有本机。
//!
//! 注释里的「回调交 UI」：presence 的事件经 [`run_presence`] 的回调交出，
//! 调用方（`controlled.rs`）再派发到主窗口；presence 的循环本身不碰任何
//! UI 类型。局域网宣告（Task 12 搬进来的整块）是本模块唯一持有主窗口
//! 句柄的部分：它的状态行直接喂设置 › 网络。

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey, Watcher};
use tokio::sync::watch;

use yq_core::auth::PasswordRecord;
use yq_core::directory::{Directory, DirectoryError, HttpDirectory, LookupReply};
use yq_core::settings::{
    CodeRefresh, PasswordStoreFile, SettingsError, SettingsFile, SettingsStore, TrustedDevices,
};
use yq_core::transport::controller::PasswordInput;

use crate::AppError;
use crate::auth_ui;
use crate::ui::MainWindowHandle;

/// 进程级 `SettingsStore` 读改写互斥锁：串行化来自界面回调、presence 注册缓存与
/// 提示条位置保存的并发 load→modify→save，防止后写覆盖先写。
static SETTINGS_RMW_LOCK: Mutex<()> = Mutex::new(());

fn lock_settings_rmw() -> MutexGuard<'static, ()> {
    SETTINGS_RMW_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// 在线心跳的周期（设计 7.10：每 30 s 一次 publish 顺带刷新在线状态）。
pub const HEARTBEAT: Duration = Duration::from_secs(30);

/// 注册被拒（401）时 assist-hint 的合并文案（Review Focus 7 的客户端面）：
/// 一个固定句子，不区分是码错还是设备不存在。
pub const REGISTRATION_REFUSED_HINT: &str = "服务器拒绝了注册：检查服务器地址与注册码";

/// 没有配置服务器地址时 assist-hint 的指引（裁决 R-2A-2：全新安装没有服
/// 务器地址，设备列表保持只有本机）。
pub const NO_SERVER_HINT: &str =
    "还没有配置服务器：在 设置 › 网络 填入服务器地址与注册码，这里会列出你的设备。";

/// 目录客户端的句柄：`dir` 与端点同一把节点私钥（`secret`）——注册的挑
/// 战签名、心跳的签名头都用它，对服务器来说「这个连接就是这个节点」。
pub struct DirectoryHandle {
    pub dir: Arc<dyn Directory>,
    pub secret: SecretKey,
}

impl DirectoryHandle {
    /// 配置了服务器地址时构造（`server_url` 为空 = 没有目录，返回
    /// `None`——裁决 R-2A-2）。`HttpDirectory::new(base, code)` 自带注册
    /// 码（裁决 R-2A-4）；构造失败（地址不是 URL）按没有目录处理并记一条
    /// 日志，错误文本里不带注册码。
    pub fn from_settings(settings: &SettingsFile, secret: SecretKey) -> Option<Self> {
        if settings.server_url.trim().is_empty() {
            return None;
        }
        match HttpDirectory::new(settings.server_url.trim(), &settings.registration_code) {
            Ok(dir) => Some(Self {
                dir: Arc::new(dir),
                secret,
            }),
            Err(error) => {
                // 错误是 reqwest 的构造失败（地址解析/客户端初始化），文本
                // 不含注册码；不打地址之外的任何东西。
                tracing::warn!(error = %error, "服务器地址不可用，目录保持未配置");
                None
            }
        }
    }
}

/// presence 循环交给调用方（再派发到主窗口）的事件。`Registered` 的短 ID
/// 要回喂本设备卡片（Task 9 报告的问题 3）；`Devices` 是设备列表（外壳设
/// 备页的「最近连接」面）；`Refused` 是注册被拒（401，合并文案见
/// [`REGISTRATION_REFUSED_HINT`]）。
#[derive(Debug, Clone)]
pub enum PresenceEvent {
    Registered { short_id: String },
    Devices(Vec<yq_core::directory::DeviceRow>),
    Refused,
    Unreachable,
}

/// 在线心跳（产品周期 [`HEARTBEAT`]）：注册拿 9 位短 ID（幂等）、地址变
/// 化即发布、每 30 s 一次心跳顺带刷新设备列表；`shutdown` 翻真即退出。
/// `settings` 是读改写的句柄（短 ID 缓存写回 settings.json）；事件经
/// `on_event` 交调用方。本机没有注册（服务器没配置/不可达）时循环照跑，
/// 每个心跳重试注册。端点按值拿（iroh 的 `Endpoint` 是廉价句柄，克隆即
/// 可）——循环要 `tokio::spawn` 出去，借用过不了 `'static`。
pub async fn run_presence(
    handle: DirectoryHandle,
    endpoint: Endpoint,
    settings: SettingsStore,
    shutdown: watch::Receiver<bool>,
    on_event: Arc<dyn Fn(PresenceEvent) + Send + Sync>,
) {
    run_presence_with_period(handle, endpoint, settings, shutdown, HEARTBEAT, on_event).await;
}

/// [`run_presence`] 带注入的心跳周期：测试用 50 ms 压周期，产品用
/// [`HEARTBEAT`]。
pub async fn run_presence_with_period(
    handle: DirectoryHandle,
    endpoint: Endpoint,
    settings: SettingsStore,
    mut shutdown: watch::Receiver<bool>,
    heartbeat: Duration,
    on_event: Arc<dyn Fn(PresenceEvent) + Send + Sync>,
) {
    // 心跳节拍 + 地址变化两路都触发发布；注册成功前只重试注册。
    let mut ticker = tokio::time::interval(heartbeat);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut watcher = endpoint.watch_addr();
    let mut registered: Option<String> = None;
    loop {
        // 一轮 = 注册（如未注册）→ 发布（地址变了或心跳到点）→ 设备列表。
        // 三步都吃 shutdown：循环里每步之间查一次。
        let tick = async {
            tokio::select! {
                _ = ticker.tick() => true,
                changed = watcher.updated() => {
                    // 端点已关闭时 watcher 断开：跳出循环，避免 100% CPU 空转。
                    changed.is_ok()
                }
                _ = shutdown.changed() => false,
            }
        };
        if !tick.await {
            break;
        }
        if registered.is_none() {
            // 别名现读现用（Task 11）：读失败记录警告并等下个心跳重试，不拿默认值覆盖。
            let snapshot = match settings.load() {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    tracing::warn!(error = %error, "settings.json 读不出来，跳过本轮注册");
                    continue;
                }
            };
            match register_self(
                handle.dir.as_ref(),
                &handle.secret,
                &snapshot.device_alias,
                &snapshot.registration_code,
                &settings,
                on_event.as_ref(),
            )
            .await
            {
                Ok(short_id) => registered = Some(short_id),
                // 401 之外（网络不可达等）只记日志，下个心跳重试；401 的
                // 合并文案已在 register_self 里经事件交出。
                Err(error) => {
                    tracing::warn!(error = %error, "注册没有成功，下个心跳重试");
                }
            }
        }
        if registered.is_some() {
            // 发布：每次心跳续在线窗口；地址变化的那一轮也走到这（同一
            // 个 `tick` 分支）。发布失败不致命，下个心跳重试。
            let addr = watcher.get();
            if let Err(error) = handle.dir.publish(&handle.secret, &addr).await {
                tracing::warn!(error = %error, "发布地址没有成功，下个心跳重试");
            }
            // 设备列表与心跳同一个循环刷新。
            match handle.dir.devices(&handle.secret).await {
                Ok(rows) => on_event(PresenceEvent::Devices(rows)),
                Err(error) => {
                    tracing::warn!(error = %error, "设备列表没有取到，下个心跳重试");
                }
            }
        }
        if *shutdown.borrow_and_update() {
            break;
        }
    }
}

/// 自注册一步（presence 循环与测试共用）：挑战签名注册、幂等，成功把 9
/// 位短 ID 写回 settings.json（缓存）并交 `Registered`；401 按 [`REGISTRATION_REFUSED_HINT`]
/// 交 `Refused`（不区分码错与设备不存在，Review Focus 7）。返回短 ID。
pub async fn register_self(
    dir: &dyn Directory,
    secret: &SecretKey,
    alias: &str,
    registration_code: &str,
    settings: &SettingsStore,
    on_event: &(dyn Fn(PresenceEvent) + Send + Sync),
) -> Result<String, DirectoryError> {
    // 别名空 = 用主机名（settings.json 的 device_alias 语义）；平台固定
    // windows（本 crate 只在 Windows 上跑）。
    let name = if alias.trim().is_empty() {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "本机".into())
    } else {
        alias.trim().to_string()
    };
    match dir
        .register(secret, &name, "windows", registration_code)
        .await
    {
        Ok(short_id) => {
            // 短 ID 写回 settings.json（串行读改写；读失败报错不拿默认值覆盖用户配置）。
            {
                let _guard = lock_settings_rmw();
                match settings.load() {
                    Ok(mut loaded) => {
                        loaded.short_id = Some(short_id.clone());
                        if let Err(error) = settings.save(&loaded) {
                            tracing::warn!(error = %error, "短 ID 没有写进 settings.json");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "settings.json 读不出来，不覆盖写入短 ID");
                    }
                }
            }
            on_event(PresenceEvent::Registered {
                short_id: short_id.clone(),
            });
            Ok(short_id)
        }
        Err(DirectoryError::Status(401)) => {
            // 错码与未知公钥都是同一个 401，客户端不分（Review Focus 7）。
            on_event(PresenceEvent::Refused);
            Err(DirectoryError::Status(401))
        }
        Err(error) => {
            on_event(PresenceEvent::Unreachable);
            Err(error)
        }
    }
}

/// connect 分发里目录目标的可测芯（Task 10）：lookup → 在线检查 → 拨号
/// 参数。失败写提示（`hint`，产品 = assist-hint，测试 = 收集器；要求
/// `Send`——这个 future 要能 `tokio::spawn`）并返回 `None`；成功返回（地
/// 址, 可选验证码载体）供 `connect_controller_addr` 使用。提示文案与核心
/// 对齐：「对方不在线」/「未找到设备」。
pub async fn resolve_directory_target(
    dir: &dyn Directory,
    secret: &SecretKey,
    short_id: &str,
    code: Option<String>,
    hint: &mut (dyn FnMut(String) + Send),
) -> Option<(EndpointAddr, Option<PasswordInput>)> {
    let reply: LookupReply = match dir.lookup(secret, short_id).await {
        Ok(reply) => reply,
        Err(_) => {
            // 未知短 ID 与目录不可达在这里是同一句（客户端不区分；
            // Review Focus 7 的界面口径）。
            hint("未找到设备".into());
            return None;
        }
    };
    if !reply.online {
        hint("对方不在线".into());
        return None;
    }
    let Some(addr) = reply.endpoint_addr else {
        // 在线窗口内但还没有地址：按离线对待（服务器对 stale presence 也
        // 回 null 地址）。
        hint("对方不在线".into());
        return None;
    };
    let password = code
        .map(PasswordInput::new)
        .filter(|input| !input.expose().is_empty());
    Some((addr, password))
}

/// 设置 › 本机信息 的别名落盘（settings.json 的 device_alias）：串行读改写，
/// 其余字段原样保留。
pub fn save_alias(
    store: &SettingsStore,
    alias: &str,
) -> Result<(), yq_core::settings::SettingsError> {
    let _guard = lock_settings_rmw();
    let mut loaded = store.load()?;
    loaded.device_alias = alias.trim().to_string();
    store.save(&loaded)
}

/// 设置 › 网络 的服务器地址与注册码落盘（settings.json 的 `server_url` /
/// `registration_code`）：串行读改写。
pub fn save_network(
    store: &SettingsStore,
    server_url: &str,
    registration_code: &str,
) -> Result<(), yq_core::settings::SettingsError> {
    let _guard = lock_settings_rmw();
    let mut loaded = store.load()?;
    loaded.server_url = server_url.trim().to_string();
    loaded.registration_code = registration_code.to_string();
    store.save(&loaded)
}

/// 设置 › 网络 的局域网发现开关落盘（settings.json 的 `lan_discovery`）：
/// 串行读改写，其余字段原样保留。
pub fn save_lan_discovery(
    store: &SettingsStore,
    enabled: bool,
) -> Result<(), yq_core::settings::SettingsError> {
    let _guard = lock_settings_rmw();
    let mut loaded = store.load()?;
    loaded.lan_discovery = enabled;
    store.save(&loaded)
}

/// 设置 › 常规 的「被远程控制时显示顶部提示条」落盘（串行读改写）。
pub fn save_overlay_show(
    store: &SettingsStore,
    show: bool,
) -> Result<(), yq_core::settings::SettingsError> {
    let _guard = lock_settings_rmw();
    let mut loaded = store.load()?;
    loaded.overlay_show = show;
    store.save(&loaded)
}

/// 被控端顶部提示条位置持久化落盘（串行读改写）。
pub fn save_overlay_pos(
    store: &SettingsStore,
    pos: yq_core::overlay::SavedOverlayPos,
) -> Result<(), yq_core::settings::SettingsError> {
    let _guard = lock_settings_rmw();
    let mut loaded = store.load()?;
    loaded.overlay_pos = Some(pos);
    store.save(&loaded)
}

/// 把 `SettingsFile.recent_devices` 映射成主窗口横向「最近连接」卡片项（最多 6 台）。
/// 在线点默认 false，由目录 `Devices` 列表和成功建链事件动态同步真实在线态。
pub fn recent_device_items(settings: &SettingsFile) -> Vec<crate::ui::RecentDeviceItem> {
    settings
        .recent_devices
        .iter()
        .take(yq_core::settings::MAX_RECENT_DEVICES)
        .map(|entry| {
            let display_id = crate::ui::group_thin_id(&entry.id);
            let name = if entry.name.trim().is_empty() {
                display_id.clone()
            } else {
                entry.name.clone()
            };
            crate::ui::RecentDeviceItem {
                id: entry.id.clone().into(),
                display_id: display_id.into(),
                name: name.into(),
                platform: entry.platform.clone().into(),
                online: false,
            }
        })
        .collect()
}

/// 把一次真正建链成功的连接写入 `settings.json` 的 `recent_devices` 并返回更新后的卡片列表。
/// 串行化读改写，且读取失败时绝不拿默认值覆盖用户配置。
pub fn record_recent_device(
    data_dir: &Path,
    id: String,
    name: String,
    platform: String,
    now_ms: u64,
) -> Option<Vec<crate::ui::RecentDeviceItem>> {
    let _guard = lock_settings_rmw();
    let store = SettingsStore::open(data_dir).ok()?;
    let mut file = match store.load() {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(error = %error, "settings.json 读不出来，跳过最近连接写入以免覆盖配置");
            return None;
        }
    };
    file.record_recent(yq_core::settings::RecentDevice {
        id,
        name,
        platform,
        last_connected_unix_ms: now_ms,
    });
    if let Err(error) = store.save(&file) {
        tracing::warn!(error = %error, "最近连接记录没有写进 settings.json");
    }
    Some(recent_device_items(&file))
}

/// 本设备卡片验证码下方的验证方式与刷新策略一句话摘要。
pub fn format_auth_summary(security: &SecuritySettings) -> String {
    let mode = if security.dual {
        "双重验证"
    } else if security.code && security.prompt {
        "验证码 / 询问"
    } else if security.code {
        "验证码连接"
    } else if security.prompt {
        "免密询问"
    } else {
        "仅可信设备"
    };
    let refresh = match security.refresh {
        CodeRefresh::Never => "永不自动刷新",
        CodeRefresh::Daily => "每日刷新",
        CodeRefresh::AfterSession => "每次远控结束刷新",
    };
    format!("{mode} · {refresh}")
}

// ===========================================================================
// 设置 › 安全（计划 Task 11）：验证方式的三档开关（auth_mode：验证码连接
// / 免密连接 / 双重验证）、验证码换新策略、访问密码（Argon2id 记录落盘）
// 与可信设备名单的读写装配。纪律（R-2A-6 / R-2A-3）：访问密码的长度门槛
// 在核心（`PasswordRecord::new_fixed`，不足 12 字符 `TooShort`），明文只
// 在设置的那一刻经内存进记录，盘上只有记录；换新策略的单一事实源在
// password.json，三档开关在 settings.json——读/写要两个存储。
// ===========================================================================

/// 设置 › 安全的界面状态（auth_mode 三布尔 + 换新策略）。`code` = 验证码
/// 连接（临时验证码/访问密码的挑战档）、`prompt` = 免密连接（弹窗档）、
/// `dual` = 双重验证（挑战过后再弹窗，同意才 Welcome）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecuritySettings {
    pub code: bool,
    pub prompt: bool,
    pub dual: bool,
    pub refresh: CodeRefresh,
}

/// 11 不足 12 个字符时界面的一行说明（裁决 R-2A-6 的客户端面）：拒绝原因
/// 讲明白，短密码会怎么被猜出来。
pub const PASSWORD_TOO_SHORT_HINT: &str = "至少 12 个字符：短密码会在冒充的机器上被离线猜出来";

/// 把访问密码的错误翻成界面的一行说明（[`PASSWORD_TOO_SHORT_HINT`]）；
/// 其他错误不是「密码太短」，不翻。
pub fn password_error_hint(error: &AppError) -> Option<&'static str> {
    match error {
        AppError::Password(yq_core::auth::AuthError::TooShort) => Some(PASSWORD_TOO_SHORT_HINT),
        _ => None,
    }
}

/// 一键生成的访问密码位数（R-2A-6：「或生成」——生成的不设长度门槛）。
pub const GENERATED_PASSWORD_LEN: usize = 16;

/// 存储层错误 → 应用错误的统一翻译（文本只带路径与原因，不带任何内容）。
fn settings_error(error: SettingsError) -> AppError {
    AppError::Startup(format!("设置存储：{error}"))
}

/// 读出设置 › 安全的当前值：三档开关来自 settings.json（缺字段按 serde 默
/// 认 = 今天的装配行为：挑战档与弹窗档都开、双重关），换新策略来自
/// password.json（未写按默认的每次被控后）。
pub fn load_security(settings: &SettingsStore, passwords: &PasswordStoreFile) -> SecuritySettings {
    let file = settings.load().unwrap_or_default();
    let refresh = passwords
        .load()
        .ok()
        .and_then(|password_file| password_file.refresh)
        .unwrap_or_default();
    SecuritySettings {
        code: file.auth_code,
        prompt: file.auth_prompt,
        dual: file.auth_dual,
        refresh,
    }
}

/// 三档开关与换新策略落盘：settings.json 读改写（服务器地址、注册码、别
/// 名等字段原样保留），password.json 读改写（访问密码的记录原样保留）。
/// 双重验证以弹窗为前提：dual 勾上时 prompt 一并置真（装配的弹窗档按
/// `prompt || dual` 挂，这里把不变量钉在存储里）。
pub fn save_security(
    settings: &SettingsStore,
    passwords: &PasswordStoreFile,
    s: SecuritySettings,
) -> Result<(), AppError> {
    let _guard = lock_settings_rmw();
    let mut loaded = settings.load().map_err(settings_error)?;
    loaded.auth_code = s.code;
    loaded.auth_prompt = s.prompt || s.dual;
    loaded.auth_dual = s.dual;
    settings.save(&loaded).map_err(settings_error)?;
    let mut file = passwords.load().map_err(settings_error)?;
    file.refresh = Some(s.refresh);
    passwords.save(&file).map_err(settings_error)?;
    Ok(())
}

/// 访问密码落盘（设置 › 安全 的「修改」）：长度门槛在核心
/// [`PasswordRecord::new_fixed`]——不足 [`yq_core::auth::FIXED_PASSWORD_MIN_LEN`]
/// 字符返回 `AuthError::TooShort`（经 [`AppError::Password`] 交给界面，翻
/// 成 [`PASSWORD_TOO_SHORT_HINT`]）。记录整体替换 password.json 的 `fixed`；
/// 换新策略等其余字段原样保留。限流表此刻没有「成功记录」可清——验证通
/// 过一直整条移除限流条目（核心 Task 2 的语义），表里只有失败计数，而失
/// 败计数刻意不动：改密码不解救正在锁定期里的来源。
pub fn set_fixed_password(store_dir: &Path, code: &str) -> Result<(), AppError> {
    let record = PasswordRecord::new_fixed(code)?;
    let store = PasswordStoreFile::open(store_dir).map_err(settings_error)?;
    let mut file = store.load().map_err(settings_error)?;
    file.fixed = Some(record);
    store.save(&file).map_err(settings_error)?;
    Ok(())
}

/// 清除访问密码（设置 › 安全）：记录置无，其余字段原样保留。
pub fn clear_fixed_password(store_dir: &Path) -> Result<(), AppError> {
    let store = PasswordStoreFile::open(store_dir).map_err(settings_error)?;
    let mut file = store.load().map_err(settings_error)?;
    file.fixed = None;
    store.save(&file).map_err(settings_error)?;
    Ok(())
}

/// 一键生成 16 字符访问密码（R-2A-6「或生成」）：与临时验证码同一张 31
/// 字符无易混字符表（getrandom + 拒绝采样）。
pub fn generate_fixed_password() -> Result<String, AppError> {
    auth_ui::random_code(GENERATED_PASSWORD_LEN)
}

/// 把「信任此设备」写进持久名单（提示的信任复选框、控制中心的「已信任此
/// 设备」）：按对端的节点公钥记（Review Focus 6——短 ID 会因重注册改变，
/// 公钥不会），permission 存实际授予的那一档，name 是名单里显示的名字。
pub fn trust_current(
    store_dir: &Path,
    remote: &EndpointId,
    permission: u8,
    name: &str,
) -> Result<(), AppError> {
    TrustedDevices::open(store_dir)
        .map_err(settings_error)?
        .grant(remote, permission, name)
        .map_err(settings_error)
}

/// 把一台设备移出持久名单（可信设备列表的每行移除）。`remote_json` 是名
/// 单的键（节点 id 的 JSON 串）；移除不存在的键是无害的空操作（核心的
/// `revoke` 语义）。
pub fn untrust(store_dir: &Path, remote_json: &str) -> Result<(), AppError> {
    TrustedDevices::open(store_dir)
        .map_err(settings_error)?
        .revoke(remote_json)
        .map_err(settings_error)
}

// —— 局域网宣告（Task 12 的被控端装配，R-T11-1 同款搬家：controlled.rs 在
// 2000 行的上限上没有余量，整块原样移到这里；本模块从这一段起持有主窗口
// 句柄——宣告状态行要喂设置 › 网络）——

/// 局域网宣告的开关轮询周期（Task 12）：settings.json 是几百字节的小文
/// 件，2 s 读一次换「关掉即 unregister」的即时性，价格可以忽略。
const ANNOUNCE_POLL: Duration = Duration::from_secs(2);

/// 宣告任务（Task 12，设计 7.2 的局域网直连被控半边）：settings.json 的
/// `lan_discovery` 开着时，端点的首个带端口直连地址出现即宣告
/// `_yqdesk._udp.local.`（TXT 带节点公钥，[`yq_core::discovery`]），地址
/// 变化 stop + 重宣告，开关翻关立即 unregister。开关与短 ID（instance 名
/// 的来源）每次醒来现读存储——设置里翻开关、注册拿到短 ID，都不用重启。
/// `shutdown` 翻真或存储打不开（按关处理）时收尾注销。宣告状态回喂设置
/// › 网络 的状态行。
pub(crate) async fn run_lan_announcer(
    endpoint: iroh::Endpoint,
    id: iroh::EndpointId,
    settings: SettingsStore,
    mut shutdown: watch::Receiver<bool>,
    window: MainWindowHandle,
) {
    let mut watcher = endpoint.watch_addr();
    let mut announcer: Option<yq_core::discovery::Announcer> = None;
    // 在宣告的是哪个 (instance, 地址) 对（评审 R-T12-3）：注册缓存进短 ID
    // 不动端点地址，只比地址会漏掉 instance 名的更新——两个都记，哪个变
    // 了都重宣告。
    let mut announced: Option<(String, std::net::SocketAddr)> = None;
    let mut status = String::new();
    // interval 的首拍立即到期：循环首轮就按当前状态处理，不必再等。
    let mut ticker = tokio::time::interval(ANNOUNCE_POLL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            changed = watcher.updated() => {
                if changed.is_err() {
                    break;
                }
            }
            _ = shutdown.changed() => break,
        }
        // 开关与文件一轮只读一次（评审 N-13-2）：开关的判定吃这份读数。
        // 读失败按关处理——宣告不出来比多宣告出去安全（评审 R-T12-2 的
        // 修法；原来的 unwrap_or_default 撞上 SettingsFile::default 的
        // 「开」，存储读坏时会把宣告翻亮）。
        let loaded = settings.load();
        let enabled = switch_from(&loaded);
        let file = loaded.unwrap_or_default();
        // 首个带端口的直连地址；SERVICE_PORT_FALLBACK（0）是「没有端口」，
        // 拿不到端口就不宣告。
        let direct = watcher
            .get()
            .ip_addrs()
            .copied()
            .find(|addr| addr.port() != yq_core::discovery::SERVICE_PORT_FALLBACK);
        match (enabled, direct) {
            (true, Some(direct)) => {
                let instance = lan_instance_name(&file, &id);
                if reannounce_needed(&announced, &instance, direct) {
                    // 名字或地址变了（或还没有宣告）：先停旧的再重宣告。
                    stop_announcer(&mut announcer, &mut announced).await;
                    match tokio::task::spawn_blocking({
                        // instance 还要进 announced（Ok 臂），闭包拿克隆；
                        // id 是 Copy 随取随用。
                        let instance = instance.clone();
                        move || yq_core::discovery::Announcer::announce(&instance, &id, direct)
                    })
                    .await
                    {
                        Ok(Ok(new)) => {
                            announcer = Some(new);
                            announced = Some((instance, direct));
                            set_status(
                                &window,
                                &mut status,
                                "局域网发现开启中：本机正在局域网里宣告，其他设备输入 IP 就能直连"
                                    .into(),
                            );
                        }
                        Ok(Err(error)) => {
                            set_status(
                                &window,
                                &mut status,
                                format!(
                                    "局域网发现开启中，但宣告没有成功：{error}（稍后自动重试）"
                                ),
                            );
                        }
                        Err(error) => {
                            set_status(
                                &window,
                                &mut status,
                                format!(
                                    "局域网发现开启中，但宣告没有成功：{error}（稍后自动重试）"
                                ),
                            );
                        }
                    }
                }
            }
            _ => {
                // 开关关了 / 没有带端口的地址：不宣告，已有的注销。
                if stop_announcer(&mut announcer, &mut announced).await {
                    set_status(
                        &window,
                        &mut status,
                        if enabled {
                            "局域网发现开启中：还没有可宣告的直连地址，出现后自动开始宣告".into()
                        } else {
                            "局域网发现已关闭".into()
                        },
                    );
                }
            }
        }
    }
    // 收尾：注销还挂着的宣告（Announcer 的 Drop 兜底，这里显式等确认）。
    stop_announcer(&mut announcer, &mut announced).await;
}

/// 停掉还挂着的宣告，返回是否真的停了一个（状态行只在状态真的变化时更
/// 新）。注销的确认最多等 500 ms——占着 async 工作线程等它不合算，放
/// `spawn_blocking`（评审 S-T12-1）。
async fn stop_announcer(
    announcer: &mut Option<yq_core::discovery::Announcer>,
    announced: &mut Option<(String, std::net::SocketAddr)>,
) -> bool {
    let Some(old) = announcer.take() else {
        *announced = None;
        return false;
    };
    *announced = None;
    // 注销的两种失败同一级响（评审 N-13-3）：注销失败与守护任务没跑完
    // （panic/运行时收尾）都不再无声吞掉——与浏览的 JoinError 臂同一类话。
    match tokio::task::spawn_blocking(move || old.stop()).await {
        Ok(Err(error)) => tracing::warn!(error = %error, "局域网宣告没有注销干净"),
        Err(error) => tracing::warn!(error = %error, "局域网宣告注销任务没有跑完"),
        Ok(Ok(())) => {}
    }
    true
}

/// 这一次醒来要不要（重）宣告（评审 S-13-2 的可测芯）：还没有宣告过，或
/// 记住的 (instance, 地址) 对与这次的读数不同，就重宣告——注册缓存进短
/// ID 不动端点地址，只比地址会漏掉 instance 名的更新（R-T12-3）。
fn reannounce_needed(
    announced: &Option<(String, std::net::SocketAddr)>,
    instance: &str,
    addr: std::net::SocketAddr,
) -> bool {
    announced.as_ref() != Some(&(instance.to_owned(), addr))
}

/// 宣告的 instance 名（brief：「YQdesk-<短 ID 或 id 前 6 位>」）：注册缓
/// 存里有 9 位短 ID 就用它，没有用节点公钥 hex 的前 6 位。
fn lan_instance_name(file: &yq_core::settings::SettingsFile, id: &iroh::EndpointId) -> String {
    match file.short_id.as_deref() {
        Some(short_id) if !short_id.trim().is_empty() => format!("YQdesk-{short_id}"),
        // 前缀派生与核心的 host record 同源（评审 N-T12-3：两处各写一个
        // 字面量会漂移）。
        _ => format!("YQdesk-{}", yq_core::discovery::id_hex_prefix(id)),
    }
}

/// 状态行只在内容变化时喂（每 2 s 一次轮询，别把同一句话连发到界面线程）。
fn set_status(window: &MainWindowHandle, current: &mut String, next: String) {
    if *current != next {
        *current = next.clone();
        window.set_discovery_status(next);
    }
}

/// 宣告开关的一次判定（评审 N-13-2 的芯：轮询与测试共用，一轮只吃一份读
/// 出来的文件）：读得出来就看开关，读不出来一律按「关」——存储坏了绝不
/// 把宣告翻亮（fail-closed，评审 R-T12-2）。
fn switch_from(file: &Result<SettingsFile, SettingsError>) -> bool {
    match file {
        Ok(file) => file.lan_discovery,
        Err(error) => {
            tracing::warn!(error = %error, "settings.json 读不出来，局域网宣告按关闭处理");
            false
        }
    }
}

/// 宣告开关的一次现读（评审 R-T12-2 的修法）：settings.json 读得出来就看
/// 开关，读不出来一律按「关」。轮询本身走 [`switch_from`]（一份读数同时
/// 供开关与 instance 名，评审 N-13-2）；本包装留给测试钉存储级的行为。
#[cfg(test)]
fn announce_switch(settings: &SettingsStore) -> bool {
    switch_from(&settings.load())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 重宣告的判定（评审 S-13-2）：还没有宣告过 → 要宣告；同一个
    /// (instance, 地址) 对 → 不重宣告；instance 变了（注册缓存进短 ID 的
    /// 那一刻）、地址没动 → 要重宣告；地址变了、instance 没动 → 要重宣
    /// 告。后两条合起来钉住「两个都记，哪个变了都重宣告」——只比地址的
    /// 旧比较在 instance 变了的那条上必须红。
    #[test]
    fn reannouncement_follows_the_instance_and_the_address_pair() {
        let addr: std::net::SocketAddr = "192.0.2.10:48120".parse().unwrap();
        let other: std::net::SocketAddr = "192.0.2.10:48121".parse().unwrap();
        // 还没有宣告：要宣告。
        assert!(
            reannounce_needed(&None, "YQdesk-123456789", addr),
            "没有宣告过就要宣告"
        );
        // 同一个 (instance, 地址) 对：不重宣告（每 2 s 醒来不再折腾）。
        assert!(
            !reannounce_needed(
                &Some(("YQdesk-123456789".into(), addr)),
                "YQdesk-123456789",
                addr
            ),
            "名字与地址都没变就不重宣告"
        );
        // instance 变了（注册拿到短 ID），地址没动：要重宣告（R-T12-3）。
        assert!(
            reannounce_needed(
                &Some(("YQdesk-a1b2c3".into(), addr)),
                "YQdesk-123456789",
                addr
            ),
            "instance 变了就要重宣告——只比地址的旧比较在这里漏掉它"
        );
        // 地址变了，instance 没动：要重宣告。
        assert!(
            reannounce_needed(
                &Some(("YQdesk-123456789".into(), addr)),
                "YQdesk-123456789",
                other
            ),
            "地址变了就要重宣告"
        );
    }

    /// 存储读坏时宣告开关按「关」——一个坏掉的 settings.json 绝不把局域
    /// 网宣告翻亮（评审 R-T12-2：fail-closed；原实现 unwrap_or_default 撞
    /// 上 SettingsFile::default 的「开」）。
    #[test]
    fn an_unreadable_settings_file_never_turns_announcement_on() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::open(dir.path()).unwrap();
        std::fs::write(dir.path().join("settings.json"), "{ broken json").unwrap();
        assert!(
            !announce_switch(&store),
            "损坏的 settings.json 绝不能把宣告翻亮"
        );
        // 显式写「开」的完整文件照常读到「开」；写「关」读到「关」
        // （SettingsFile 的字段没有 serde 级的缺省：写完整的 JSON）。
        let full = |discovery: bool| {
            format!(
                "{{\"server_url\":\"\",\"registration_code\":\"\",\"device_alias\":\"\",\
                 \"short_id\":null,\"lan_discovery\":{discovery},\
                 \"auth_code\":true,\"auth_prompt\":true,\"auth_dual\":false}}"
            )
        };
        std::fs::write(dir.path().join("settings.json"), full(true)).unwrap();
        assert!(announce_switch(&store), "开关开着就要宣告");
        std::fs::write(dir.path().join("settings.json"), full(false)).unwrap();
        assert!(!announce_switch(&store), "开关关着就不宣告");
    }

    #[test]
    fn corrupt_settings_file_is_not_overwritten_by_record_recent_device() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let corrupt = "{ not valid json";
        std::fs::write(&path, corrupt).unwrap();
        assert!(
            record_recent_device(
                dir.path(),
                "123456789".into(),
                "测试机".into(),
                "windows".into(),
                1_700_000_000_000,
            )
            .is_none(),
            "settings.json 损坏时必须拒绝覆盖并返回 None"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            corrupt,
            "损坏的 settings.json 内容不得被默认值覆盖"
        );
    }
}
