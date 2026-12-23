//! 被控端授权装配（计划 Task 9）：临时验证码的内存生成与按策略换新、
//! 核心三源里前两源（持久可信名单 → 会话宽限）的 trusted 闭包，以及把
//! 临时码、可选的固定访问密码与失败限流接成核心 Task 4
//! [`PasswordVerifier`] 的验证器。弹窗那一源不在这里——它归
//! `controlled.rs` 的界面提示。
//!
//! 纪律（裁决 R-2A-3）：临时验证码的明文只活在 [`AuthState::temp_code`]
//! 里——本设备卡片要显示它，除此之外哪里都不去：不落盘、不进日志、不进
//! `Debug`。磁盘上只有 Argon2id 记录（password.json，Task 11 管）与失败
//! 计数（auth_state.json，本文件的验证器写）。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use iroh::EndpointId;

use yq_core::auth::{GraceTrust, PasswordRecord, RateLimiterState, verify_proof};
use yq_core::protocol::RejectReason;
use yq_core::settings::{AuthStateFile, CodeRefresh, TrustedDevices};
use yq_core::transport::controlled::{
    AuthHooks, ConnectRequest, Decision, PasswordAttemptError, PasswordVerifier,
};
use yq_core::transport::controller::PasswordInput;

use crate::AppError;

/// 随机码的字符集（Task 11 起公开）：31 个字符，没有 0/O、1/I/L 这类易混
/// 字符（口头转述不歧义）。临时验证码与一键生成的访问密码共用。
pub const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// 临时验证码的位数。
const TEMP_CODE_LEN: usize = 8;

/// 被控端授权的内存状态：当前临时验证码（Argon2id 记录 + 明文）、失败限流
/// 表，以及换新策略要用的两个事实——本机自己的节点 id 与当前码的创建时刻。
pub struct AuthState {
    /// 当前临时验证码的 Argon2id 记录。换新走整体替换（经写锁）；验证器
    /// 与挑战盐只读它。
    pub temp: RwLock<PasswordRecord>,
    /// 临时验证码的明文只活在内存（卡片要显示它）。永不写盘、永不日志。
    pub temp_code: RwLock<PasswordInput>,
    /// 失败限流表。std 的阻塞锁（评审 R2）：临界区是纯内存的表操作、验证
    /// 器的特性方法都是同步的、任何 await 都不持锁，`auth_state.json` 的
    /// 落盘也在锁释放之后——阻塞锁把 `try_lock` 的两个坏失败方向
    /// （locked() 的 fail-open、verify() 的烧机会）连根去掉。
    pub limiter: std::sync::Mutex<RateLimiterState>,
    /// 本机自己的节点 id：证明的转录绑定两端身份（核心 Task 2 的
    /// `verify_proof`），缺了哪一端都验不过。装配时从端点带来。
    pub controlled: EndpointId,
    /// 当前临时验证码的创建时刻（unix ms）：Daily 换新的跨天锚点。不落盘
    /// ——重启后按新的时刻起算，与裁决 R-2A-3 同向：换新只会更早不会更晚。
    pub rotation_unix_ms: AtomicU64,
}

impl AuthState {
    /// 装配起点：锚点记成创建时刻。
    pub fn new(
        temp: PasswordRecord,
        temp_code: PasswordInput,
        limiter: RateLimiterState,
        controlled: EndpointId,
        now_unix_ms: u64,
    ) -> Self {
        Self {
            temp: RwLock::new(temp),
            temp_code: RwLock::new(temp_code),
            limiter: std::sync::Mutex::new(limiter),
            controlled,
            rotation_unix_ms: AtomicU64::new(now_unix_ms),
        }
    }
}

/// 从 [`CODE_ALPHABET`] 生成 `len` 位随机串：getrandom 取随机、拒绝采样
/// （字母表 31 个字符不整除一个字节，丢掉 248..256 的读数，每个字符严格
/// 等概率）。临时验证码（8 位）与一键生成的访问密码（16 位，Task 11）共用。
pub fn random_code(len: usize) -> Result<String, AppError> {
    let top = 256 - 256 % CODE_ALPHABET.len();
    let mut code = String::with_capacity(len);
    let mut byte = [0u8; 1];
    while code.chars().count() < len {
        getrandom::getrandom(&mut byte)
            .map_err(|e| AppError::Startup(format!("生成随机码：{e}")))?;
        if (byte[0] as usize) < top {
            code.push(CODE_ALPHABET[byte[0] as usize % CODE_ALPHABET.len()] as char);
        }
    }
    Ok(code)
}

/// 生成 8 位临时验证码：getrandom 取随机、字符集无易混字符，并对明文现做
/// 一条 Argon2id 记录。明文只出现在返回值里（卡片显示、主控端作答用）。
pub fn generate_temp_code() -> Result<(PasswordInput, PasswordRecord), AppError> {
    let code = random_code(TEMP_CODE_LEN)?;
    let record = PasswordRecord::new(&code)
        .map_err(|e| AppError::Startup(format!("生成临时验证码记录：{e}")))?;
    Ok((PasswordInput::new(code), record))
}

/// 把 [`AuthState`] 里的临时验证码、可选的固定访问密码记录与限流表接成
/// 核心 Task 4 的 `PasswordVerifier`：
///
/// - `challenge_salt()` 严格交替返回 temp.salt / fixed.salt（fixed 未设则
///   只 temp）——核心每条连接最多 3 次挑战（`MAX_PASSWORD_ATTEMPTS`），
///   交替正好覆盖两把盐加一次手误；
/// - `verify()` 对两份记录分别 `verify_proof`，任一通过即 Ok（同时按限流
///   器的既定语义清掉该来源的失败计数）；失败记 limiter，快照落盘
///   auth_state.json——重启不清零（Review Focus 1）；
/// - `locked()` 用限流器的只读检查（不计数）：锁定中的来源在写出任何挑战
///   之前就被拒掉，一条盐也不烧（裁决 R-2A-14）。
pub fn password_verifier(
    state: Arc<AuthState>,
    fixed: Option<PasswordRecord>,
    store_dir: PathBuf,
    prompt_after_proof: bool,
) -> Arc<dyn PasswordVerifier> {
    Arc::new(AssembledVerifier {
        state,
        fixed,
        store_dir,
        prompt_after_proof,
        challenge_index: AtomicUsize::new(0),
    })
}

/// 核心 Task 4 的 `PasswordVerifier` 实现：两份记录、交替的挑战盐、
/// 失败限流与快照落盘。
struct AssembledVerifier {
    state: Arc<AuthState>,
    /// 固定访问密码的记录（password.json 的 `fixed`）；未设置时只考临时码。
    fixed: Option<PasswordRecord>,
    /// auth_state.json 的落盘目录（应用数据目录根）。
    store_dir: PathBuf,
    /// 双重验证（Task 11）：真值时核心的阶梯把答对的证明送进提示档——验
    /// 证码答对之后仍要弹窗，同意才 Welcome（核心 `PasswordVerifier::
    /// prompt_after_proof` 的默认是假，既有装配不变）。
    prompt_after_proof: bool,
    /// 挑战盐的交替计数：偶数次取 temp.salt，奇数次取 fixed.salt。计数在
    /// 验证器（即所有对端）之间共享（评审 N3）：交错握手会 skew「3 次挑
    /// 战覆盖两把盐」的可用性，但无害于安全——`verify` 对两份记录都验，
    /// 拿到哪把盐都对得上答案；接受回合本就顺序进行（一次一条连接），
    /// 这个性质留给并发化的任务先解决。
    challenge_index: AtomicUsize,
}

/// 对端节点 id 的键串：与可信名单、pin 文件同一形状（serde 的 JSON 字符串）。
/// 序列化按核心的结论不可能失败；这里不 unwrap——失败返回 None，调用方
/// 往失败计数（或没锁）的方向收，绝不会把两个对端记进同一个格子。
fn remote_key(remote: &EndpointId) -> Option<String> {
    serde_json::to_string(remote).ok()
}

/// 当前 UNIX 毫秒：限流与落盘的时钟（存储层读真钟，纯逻辑注入时间）。
/// 时钟回拨到纪元之前时映射成 0——这对限流器是收得最紧的方向（评审
/// N2）：`check` 在 `now < locked_until` 时保持锁定，0 < 真实的锁定时刻
/// 恒成立，锁定中的来源被继续拒掉；反之核心令牌钟的 `u64::MAX`（「无法
/// 作证」）用在限流表上会把一切锁定判成过期（fail-open），还会把新记的
/// 失败永远钉在未来（`saturating_sub` 永远到不了窗口期，锁定期不清）。
/// 两种时钟坏了都是 Windows 上的非起点状态，这里只固定方向。
fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 读锁，毒化时取回内部值（与 crate 内 `lock_shared` 同一处理）。
fn read_lock<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// 写锁，同上。
fn write_lock<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

/// 限流表的阻塞锁（评审 R2）：毒化时取回内部值（与本文件的
/// read_lock/write_lock 同一处理）。临界区是纯内存的表操作，特性方法都
/// 是同步的，任何 await 都不持锁，落盘在锁释放之后——阻塞等待没有失败
/// 方向，`try_lock` 的「占用」两个映射（locked 的「没锁」、verify 的烧
/// 机会）就都不存在了。
fn limiter_lock(
    limiter: &std::sync::Mutex<RateLimiterState>,
) -> std::sync::MutexGuard<'_, RateLimiterState> {
    limiter.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PasswordVerifier for AssembledVerifier {
    fn challenge_salt(&self) -> Option<[u8; 16]> {
        let index = self.challenge_index.fetch_add(1, Ordering::Relaxed);
        match (index % 2 == 1, self.fixed.as_ref()) {
            (true, Some(fixed)) => Some(fixed.salt),
            // 第一轮、第三轮（手误重试），以及没设固定密码的一切轮次：
            // 临时验证码的盐。
            _ => Some(read_lock(&self.state.temp).salt),
        }
    }

    fn locked(&self, remote: &EndpointId) -> Option<u64> {
        // 只读检查，不计数（裁决 R-2A-14）。阻塞锁：拿不到就是等，没有
        // 「按没锁处理」的失败分支（评审 R2）。
        let key = remote_key(remote)?;
        let limiter = limiter_lock(&self.state.limiter);
        limiter.check(&key, unix_ms()).err()
    }

    fn prompt_after_proof(&self) -> bool {
        // 双重验证（Task 11）：装配按 auth_mode 的 dual 勾选喂进来。
        self.prompt_after_proof
    }

    fn verify(
        &self,
        remote: &EndpointId,
        server_nonce: &[u8; 32],
        client_nonce: &[u8; 16],
        proof: &[u8; 32],
    ) -> Result<(), PasswordAttemptError> {
        let key = remote_key(remote)
            .ok_or_else(|| PasswordAttemptError::Internal("对端身份序列化失败".into()))?;
        // 两份记录分别 verify_proof；任一通过 = Ok。证明的转录里绑了挑战
        // 的盐：非当轮盐算出的证明对不上另一把，两个检查不会串。
        let mut matched = {
            let temp = read_lock(&self.state.temp);
            verify_proof(
                &temp.hash,
                &temp.salt,
                server_nonce,
                client_nonce,
                remote,
                &self.state.controlled,
                proof,
            )
        };
        if !matched && let Some(fixed) = self.fixed.as_ref() {
            matched = verify_proof(
                &fixed.hash,
                &fixed.salt,
                server_nonce,
                client_nonce,
                remote,
                &self.state.controlled,
                proof,
            );
        }

        // 限流：成功清掉该来源的计数（核心的既定语义），失败记一次并拿
        // 新触发的锁定毫秒。锁定中的来源本不该走到这（locked 在写出挑战
        // 前已拒）；真走到也不再计数，按锁定期拒绝。阻塞锁：没有
        // 「表被占用就报 Internal 烧掉一次机会」的分支（评审 R2）。
        let mut limiter = limiter_lock(&self.state.limiter);
        if let Err(remaining) = limiter.check(&key, unix_ms()) {
            return Err(PasswordAttemptError::Locked(remaining));
        }
        let triggered = if matched {
            limiter.record_success(&key, unix_ms());
            0
        } else {
            limiter.record_failure(&key, unix_ms())
        };
        // 快照落盘——锁定触发的这一次也要写进去（重启不清零，Review
        // Focus 1）。剪枝跟着限流器自己的窗口走（裁决 R-2A-13 的应用半
        // 边：save_with_config(.., limiter.config())），不是默认窗口——
        // 自定义更长窗口下的部分计数跨重启才接得上。写失败只记日志：内
        // 存里的计数照常生效，重启后从上一次成功的快照继续。这是同步
        // verify 里的一次小 JSON 落盘（既有代码库形态）；它要真长大了，
        // spawn_blocking 的搬家点就在这。（评审 N4：现状可接受，搬家点
        // 在此备案。）
        let config = limiter.config();
        let snapshot = limiter.snapshot();
        drop(limiter);
        let auth_state = AuthStateFile::open(&self.store_dir);
        if let Err(error) = auth_state.and_then(|file| file.save_with_config(&snapshot, config)) {
            tracing::warn!(error = %error, "限流快照没有写进 auth_state.json");
        }
        if matched {
            Ok(())
        } else if triggered > 0 {
            Err(PasswordAttemptError::Locked(triggered))
        } else {
            Err(PasswordAttemptError::Wrong)
        }
    }
}

/// 核心阶梯第一档的 trusted 闭包：持久可信名单优先（Task 11 的「信任此
/// 设备」写它），其次是会话宽限（Task 13 的断线重连用）。名单读取失败
/// 按不在名单处理——宁可弹窗问人，不可错放。返回类型与核心
/// `AuthHooks::trusted` 同型：计划把这一型写在签名里，allow 保它逐字。
#[allow(clippy::type_complexity)]
pub fn trusted_closure(
    trusted: Arc<TrustedDevices>,
    grace: Arc<GraceTrust>,
) -> Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync> {
    Arc::new(move |remote| match trusted.permission_of(remote) {
        Ok(Some(perm)) => Some(perm),
        Ok(None) => grace.granted(remote),
        Err(error) => {
            tracing::warn!(error = %error, "可信名单读取失败，按不在名单处理");
            grace.granted(remote)
        }
    })
}

/// 验证码换新策略（Task 11 的设置改它）：AfterSession = 每轮会话结束换新；
/// Daily = 跨天换新（跨天锚点是当前码的创建时刻，UTC 日界）；Never =
/// 本进程不换。换新生成新码并整体替换 [`AuthState`] 里的记录与明文，锚点
/// 记成本次时刻。
pub fn rotate_temp_code(
    state: &AuthState,
    policy: CodeRefresh,
    now_unix_ms: u64,
) -> Result<(), AppError> {
    const DAY_MS: u64 = 86_400_000;
    match policy {
        CodeRefresh::Never => Ok(()),
        CodeRefresh::Daily
            if now_unix_ms / DAY_MS == state.rotation_unix_ms.load(Ordering::Relaxed) / DAY_MS =>
        {
            Ok(())
        }
        _ => {
            let (code, record) = generate_temp_code()?;
            // 记录与明文在同一段临界区里换掉（评审 N1）：两把写锁都攥在手
            // 里再落笔，读者配不到「新记录 + 旧明文」的中间态。（产品里换
            // 新只发生在会话结束的顺序分支上，与验证器/卡片并发的机会本
            // 就没有；这一段把不变量钉在代码里，后面的任务并发化时不会踩。）
            let mut temp = write_lock(&state.temp);
            let mut plaintext = write_lock(&state.temp_code);
            *temp = record;
            *plaintext = code;
            drop(temp);
            drop(plaintext);
            state.rotation_unix_ms.store(now_unix_ms, Ordering::Relaxed);
            Ok(())
        }
    }
}

/// 阶梯钩子三件里 trusted 闭包的类型（核心 `AuthHooks::trusted` 同型）。
#[allow(clippy::type_complexity)]
type TrustedFn = Arc<dyn Fn(&EndpointId) -> Option<u8> + Send + Sync>;

/// 自动接受模式（`--auto-accept view|control`）的阶梯钩子装配（Task 9
/// 评审 F1/R1）：一张本机签发的有效票据仍是硬条件——
///
/// - 第一档恒不认人：自动接受不认身份，谁都不直接放行；
/// - 第三档不设（`password: None`）：令牌不是验证码，不给任何挑战；
/// - 提示档恒答（核心把「票据档是否接住」随 `ConnectRequest::ticket_ok`
///   递给提示）：持本机未过期令牌的对端按 `wish` 拿自动权限（授予仍经
///   核心的 `clamp_grant`，与旧的 `Decision::Allow` 同一钳制）；没带着
///   （或带着错的、全零的）令牌的对端按 `BadToken` 拒绝——旧
///   `accept_controller_with` 路径 hello_verdict 的可观察行为原样。
///
/// 敢走进 `--auto-accept` 的机器本来就是无人值守的：它的唯一凭据就是那张
/// 挂出去的票。
pub fn auto_accept_hooks(wish: u8) -> AuthHooks {
    AuthHooks {
        trusted: Arc::new(|_: &EndpointId| None) as TrustedFn,
        password: None,
        prompt: Some(Box::new(move |request: ConnectRequest| {
            Box::pin(async move {
                if request.ticket_ok {
                    Decision::Allow(wish)
                } else {
                    Decision::Reject(RejectReason::BadToken)
                }
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
        })),
    }
}
