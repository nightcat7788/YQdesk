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
//! 调用方（`controlled.rs`）再派发到主窗口——这个模块不碰任何 UI 类型。

use std::sync::Arc;
use std::time::Duration;

use iroh::{Endpoint, EndpointAddr, SecretKey, Watcher};
use tokio::sync::watch;

use yq_core::directory::{Directory, DirectoryError, HttpDirectory, LookupReply};
use yq_core::settings::{SettingsFile, SettingsStore};
use yq_core::transport::controller::PasswordInput;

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
    let alias = {
        let loaded = settings.load().unwrap_or_default();
        loaded.device_alias
    };
    loop {
        // 一轮 = 注册（如未注册）→ 发布（地址变了或心跳到点）→ 设备列表。
        // 三步都吃 shutdown：循环里每步之间查一次。
        let tick = async {
            tokio::select! {
                _ = ticker.tick() => true,
                changed = watcher.updated() => {
                    // 地址变了：立即发布（watcher 的首值也算一次——端点刚
                    // 上线时地址从无到有）。
                    let _ = changed;
                    true
                }
                _ = shutdown.changed() => false,
            }
        };
        if !tick.await {
            break;
        }
        if registered.is_none() {
            match register_self(
                handle.dir.as_ref(),
                &handle.secret,
                &alias,
                &settings.load().unwrap_or_default().registration_code,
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
            // 短 ID 写回 settings.json（缓存；别名与网络字段原样保留）。
            let mut loaded = settings.load().unwrap_or_default();
            loaded.short_id = Some(short_id.clone());
            if let Err(error) = settings.save(&loaded) {
                tracing::warn!(error = %error, "短 ID 没有写进 settings.json");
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
        Err(error) => Err(error),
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

/// 设置 › 本机信息 的别名落盘（settings.json 的 device_alias）：读改写，
/// 其余字段原样保留。改动下次注册时随 `RegisterRequest.name` 带上。
pub fn save_alias(
    store: &SettingsStore,
    alias: &str,
) -> Result<(), yq_core::settings::SettingsError> {
    let mut loaded = store.load()?;
    loaded.device_alias = alias.trim().to_string();
    store.save(&loaded)
}

/// 设置 › 网络 的服务器地址与注册码落盘（settings.json 的 `server_url` /
/// `registration_code`）：读改写。空地址 = 未配置（裁决 R-2A-2），下一轮
/// presence 起生效；改动后注册码只进 settings.json，不进日志。
pub fn save_network(
    store: &SettingsStore,
    server_url: &str,
    registration_code: &str,
) -> Result<(), yq_core::settings::SettingsError> {
    let mut loaded = store.load()?;
    loaded.server_url = server_url.trim().to_string();
    loaded.registration_code = registration_code.to_string();
    store.save(&loaded)
}
