//! 授权装配的无头测试（计划 Task 9）：只测 `auth_ui` 的装配逻辑，不开窗
//! （窗口断言归外壳的 `ui_snapshots`）。纪律：临时验证码的明文是本机运行
//! 秘密——不打印、不进断言消息；两份 `PasswordRecord` 不用 `==` 比较
//! （评审规则：derive 的比较非常数时间），改比公开的盐；数据目录全用
//! 临时目录，不碰用户真实数据；不碰网络。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::PoisonError;
use std::time::Duration;

use iroh::{EndpointAddr, SecretKey};
use tempfile::tempdir;
use tokio::time::timeout;

use yq_app_desktop::auth_ui;
use yq_app_desktop::controller::{TargetKind, classify_target};
use yq_app_desktop::settings_ui;
use yq_app_desktop::settings_ui::{DirectoryHandle, PresenceEvent};
use yq_core::auth::{GraceTrust, PasswordRecord, RateLimiterState, compute_proof, proof_key};
use yq_core::directory::{Directory, FakeDirectory};
use yq_core::protocol::{Capabilities, Codec, RejectReason, our_features, permission};
use yq_core::settings::{
    AuthStateFile, CodeRefresh, PasswordFile, PasswordStoreFile, SettingsStore, TrustedDevices,
};
use yq_core::ticket::new_ticket;
use yq_core::transport::controlled::PasswordAttemptError;
use yq_core::transport::controlled::{
    AcceptOutcome, TicketTokens, VideoOffer, accept_controller_auth_within,
};
use yq_core::transport::controller::{ConnectError, connect_controller_within};
use yq_core::transport::{EndpointConfig, build_endpoint};

/// 证明应答测试的 30 s 外界（`auth_handshake` 的 ARGON_BOUND 同值）：debug
/// 构建的 Argon2id 在忙机器上一次要上秒，这个界只防挂起，不当速度断言。
const ARGON_BOUND: Duration = Duration::from_secs(30);

/// 换码测试用的注入时钟值（任意的现实量级 UNIX 毫秒；跨天边界相对它算）。
const NOW: u64 = 1_766_000_000_000;

/// 测试用的固定访问密码（夹具，不是机密）：≥ 12 字符。
const FIXED_CODE: &str = "fixed-access-password";

/// 一个确定性的节点 id。
fn test_id(byte: u8) -> iroh::EndpointId {
    SecretKey::from([byte; 32]).public()
}

/// 当前 UNIX 毫秒。限流落盘用真实时钟：AuthStateFile 保存前会按墙钟剪枝，
/// 假时间戳会在写盘前被当成过期丢掉（Task 3 的既有测试同一结论）。
fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("测试机的时钟在 UNIX 纪元之后")
        .as_millis() as u64
}

/// 读共享读锁，毒化时取回内部值（与 crate 内 lock_shared 同一处理）。
fn read_temp_code(auth: &auth_ui::AuthState) -> String {
    auth.temp_code
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .expose()
        .to_owned()
}

fn read_salt(auth: &auth_ui::AuthState) -> [u8; 16] {
    auth.temp
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .salt
}

/// 空的限流表（默认配置）。
fn empty_limiter() -> RateLimiterState {
    RateLimiterState::default()
}

/// 装一个验证器：临时码 + 可选固定密码 + 限流落盘到给定目录。
fn verifier_for(
    auth: &Arc<auth_ui::AuthState>,
    fixed: Option<PasswordRecord>,
    dir: &Path,
) -> Arc<dyn yq_core::transport::controlled::PasswordVerifier> {
    auth_ui::password_verifier(Arc::clone(auth), fixed, dir.to_path_buf())
}

/// 按核心 Task 2 的构造算一份证明（controller = 主控端，controlled = 本机）。
fn proof_for(
    code: &str,
    salt: [u8; 16],
    server_nonce: [u8; 32],
    client_nonce: [u8; 16],
    controller: &iroh::EndpointId,
    controlled: &iroh::EndpointId,
) -> [u8; 32] {
    let key = proof_key(code, &salt).expect("测试：派生证明密钥失败");
    compute_proof(
        &key,
        &salt,
        &server_nonce,
        &client_nonce,
        controller,
        controlled,
    )
}

/// 递归收集目录下的全部文件（装配一轮后逐个扫字节用）。
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Review Focus 4：装配一轮（生成、落固定密码记录、一次错答触发限流落盘、
/// 换一次码）之后，数据目录里任何文件的字节都不含临时验证码的明文。
#[test]
fn the_temp_code_is_never_written_to_disk() {
    let dir = tempdir().expect("测试：临时目录");
    let data_dir = dir.path();

    let (code, record) = auth_ui::generate_temp_code().expect("测试：生成临时验证码");
    let auth = Arc::new(auth_ui::AuthState::new(
        record,
        code,
        empty_limiter(),
        test_id(1),
        now_unix_ms(),
    ));
    // 固定密码记录落盘（password.json 只存记录）。
    let fixed = PasswordRecord::new_fixed(FIXED_CODE).expect("测试：固定密码记录");
    PasswordStoreFile::open(data_dir)
        .expect("测试：打开 password 存储")
        .save(&PasswordFile {
            fixed: Some(fixed),
            refresh: None,
        })
        .expect("测试：保存 password 存储");
    // 验证器就位，一次错答把限流快照写进 auth_state.json。
    let verifier = verifier_for(&auth, None, data_dir);
    let remote = test_id(2);
    let salt = read_salt(&auth);
    let wrong = proof_for(
        "not-the-code",
        salt,
        [7u8; 32],
        [8u8; 16],
        &remote,
        &auth.controlled,
    );
    assert!(
        matches!(
            verifier.verify(&remote, &[7u8; 32], &[8u8; 16], &wrong),
            Err(PasswordAttemptError::Wrong)
        ),
        "错答必须报 Wrong，才有失败计数可落盘"
    );
    // 换一次码：第二个明文同样不许落盘。
    let first = read_temp_code(&auth);
    auth_ui::rotate_temp_code(&auth, CodeRefresh::AfterSession, now_unix_ms() + 1_000)
        .expect("测试：换码");

    // 两个明文都必须存在且不同，扫描才有意义；明文本身绝不进消息。
    let second = read_temp_code(&auth);
    if first == second {
        panic!("换码后明文没有变，扫描失去意义");
    }
    // 装配一轮写出的存储文件确实在盘上。
    assert!(
        data_dir.join("password.json").exists(),
        "固定密码记录应已落盘"
    );
    assert!(
        data_dir.join("auth_state.json").exists(),
        "限流快照应已落盘"
    );

    let mut files = Vec::new();
    collect_files(data_dir, &mut files);
    assert!(files.len() >= 2, "数据目录里应有存储文件");
    for path in files {
        let bytes = std::fs::read(&path).expect("测试：读回文件");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains(first.as_str()) && !text.contains(second.as_str()),
            "临时验证码的明文落进了 {}",
            path.display()
        );
    }
}

/// AfterSession 策略：换新后 `AuthState.temp` 变了（盐必换新，记录随之
/// 整体改变）、`temp_code` 变了。
#[test]
fn rotate_after_session_changes_the_record() {
    let (code, record) = auth_ui::generate_temp_code().expect("测试：生成临时验证码");
    let auth = Arc::new(auth_ui::AuthState::new(
        record,
        code,
        empty_limiter(),
        test_id(3),
        NOW,
    ));
    let salt_before = read_salt(&auth);
    let code_before = read_temp_code(&auth);

    auth_ui::rotate_temp_code(&auth, CodeRefresh::AfterSession, NOW + 1_000).expect("测试：换码");

    assert_ne!(
        read_salt(&auth),
        salt_before,
        "换新必须生成新盐（记录整体改变）"
    );
    if read_temp_code(&auth) == code_before {
        panic!("换新后明文验证码没有变");
    }
}

/// Daily 策略：同一天 rotate 不变、次日变（跨天锚点是当前码的创建时刻）。
#[test]
fn daily_rotation_only_crosses_a_day() {
    const DAY_MS: u64 = 86_400_000;
    let (code, record) = auth_ui::generate_temp_code().expect("测试：生成临时验证码");
    let auth = Arc::new(auth_ui::AuthState::new(
        record,
        code,
        empty_limiter(),
        test_id(4),
        NOW,
    ));
    let salt_before = read_salt(&auth);

    // 锚点所在那一天的最后一毫秒：同一天，不换。
    let same_day_end = (NOW / DAY_MS + 1) * DAY_MS - 1;
    auth_ui::rotate_temp_code(&auth, CodeRefresh::Daily, same_day_end).expect("测试：同天换码");
    assert_eq!(read_salt(&auth), salt_before, "同一天不得换新");

    // 次日的第一毫秒：换。
    let next_day_start = (NOW / DAY_MS + 1) * DAY_MS + 1;
    auth_ui::rotate_temp_code(&auth, CodeRefresh::Daily, next_day_start).expect("测试：跨天换码");
    assert_ne!(read_salt(&auth), salt_before, "跨天必须换新");
}

/// 两份记录都在时：临时验证码与访问密码各验一次通过，错误码报 Wrong。
#[tokio::test]
async fn the_verifier_accepts_temp_then_fixed() {
    timeout(ARGON_BOUND, async {
        let dir = tempdir().expect("测试：临时目录");
        let (code, record) = auth_ui::generate_temp_code().expect("测试：生成临时验证码");
        let fixed = PasswordRecord::new_fixed(FIXED_CODE).expect("测试：固定密码记录");
        let fixed_salt = fixed.salt;
        let auth = Arc::new(auth_ui::AuthState::new(
            record,
            code,
            empty_limiter(),
            test_id(5),
            now_unix_ms(),
        ));
        let verifier = verifier_for(&auth, Some(fixed), dir.path());
        let remote = test_id(6);
        let salt = read_salt(&auth);
        let temp_plain = read_temp_code(&auth);

        // 临时验证码的证明：过。
        let temp_proof = proof_for(
            &temp_plain,
            salt,
            [1u8; 32],
            [2u8; 16],
            &remote,
            &auth.controlled,
        );
        assert!(
            verifier
                .verify(&remote, &[1u8; 32], &[2u8; 16], &temp_proof)
                .is_ok(),
            "正确的临时验证码必须通过"
        );
        // 访问密码的证明：过。
        let fixed_proof = proof_for(
            FIXED_CODE,
            fixed_salt,
            [3u8; 32],
            [4u8; 16],
            &remote,
            &auth.controlled,
        );
        assert!(
            verifier
                .verify(&remote, &[3u8; 32], &[4u8; 16], &fixed_proof)
                .is_ok(),
            "正确的访问密码必须通过"
        );
        // 错误码：报 Wrong（不锁——只错一次）。
        let bad_proof = proof_for(
            "wrongcode",
            salt,
            [5u8; 32],
            [6u8; 16],
            &remote,
            &auth.controlled,
        );
        assert!(
            matches!(
                verifier.verify(&remote, &[5u8; 32], &[6u8; 16], &bad_proof),
                Err(PasswordAttemptError::Wrong)
            ),
            "错误码必须报 Wrong"
        );
    })
    .await
    .expect("验证码应答必须在 30 s 内完成");
}

/// 错 5 次：第五次返回 `Locked`，且 `auth_state.json` 里能读到锁定条目
/// （键是对端 id 的 JSON 形，count = 5，locked_until 在未来）——重启不清零
/// 的落盘半边（Review Focus 1）。
#[tokio::test]
async fn the_verifier_persists_failures() {
    timeout(ARGON_BOUND, async {
        let dir = tempdir().expect("测试：临时目录");
        let (code, record) = auth_ui::generate_temp_code().expect("测试：生成临时验证码");
        let auth = Arc::new(auth_ui::AuthState::new(
            record,
            code,
            empty_limiter(),
            test_id(7),
            now_unix_ms(),
        ));
        let verifier = verifier_for(&auth, None, dir.path());
        let remote = test_id(8);
        let salt = read_salt(&auth);
        let wrong = proof_for(
            "guessing-1",
            salt,
            [9u8; 32],
            [4u8; 16],
            &remote,
            &auth.controlled,
        );
        let now = now_unix_ms();
        for attempt in 0..5u32 {
            let result = verifier.verify(&remote, &[9u8; 32], &[4u8; 16], &wrong);
            if attempt < 4 {
                assert!(
                    matches!(result, Err(PasswordAttemptError::Wrong)),
                    "第 {} 次错答应报 Wrong",
                    attempt + 1
                );
            } else {
                assert!(
                    matches!(result, Err(PasswordAttemptError::Locked(_))),
                    "第五次错答必须触发锁定"
                );
            }
        }
        // 从 auth_state.json 把锁定条目读回来：不只是「文件存在」。
        let entries = AuthStateFile::open(dir.path())
            .expect("测试：打开 auth_state 存储")
            .load()
            .expect("测试：读回 auth_state.json");
        let remote_key = serde_json::to_string(&remote).expect("测试：序列化对端 id");
        let entry = entries
            .get(&remote_key)
            .expect("锁定条目必须写进 auth_state.json");
        assert_eq!(entry.count, 5, "五次失败必须都在计数里");
        assert!(entry.locked_until_unix_ms > now, "锁定期必须在未来");
    })
    .await
    .expect("验证码应答必须在 30 s 内完成");
}

/// trusted 闭包：持久可信名单优先，其次会话宽限；两处都记着时名单赢。
#[tokio::test]
async fn trusted_closure_prefers_the_persistent_list() {
    let dir = tempdir().expect("测试：临时目录");
    let trusted = Arc::new(TrustedDevices::open(dir.path()).expect("测试：打开可信名单"));
    let old_friend = test_id(9);
    trusted
        .grant(&old_friend, permission::CONTROL, "老朋友")
        .expect("测试：写可信名单");
    let grace = Arc::new(GraceTrust::new());
    let reconnecting = test_id(10);
    grace.remember(&reconnecting, permission::VIEW, Duration::from_secs(120));

    let closure = auth_ui::trusted_closure(Arc::clone(&trusted), Arc::clone(&grace));
    // 名单里的：名单的权限。
    assert_eq!(closure(&old_friend), Some(permission::CONTROL));
    // 只有宽限的：宽限的权限。
    assert_eq!(closure(&reconnecting), Some(permission::VIEW));
    // 两处都记着：持久名单优先。
    trusted
        .grant(&reconnecting, permission::CONTROL, "后来进了名单")
        .expect("测试：写可信名单");
    assert_eq!(closure(&reconnecting), Some(permission::CONTROL));
    // 谁都不在：None（去弹窗）。
    assert_eq!(closure(&test_id(11)), None);
}

/// R2（Task 9 评审）：限流表是 std 的阻塞锁之后，毒化也夺不走它的语义——
/// 持锁方 panic 毒化了锁，后续的验证照常：一次对答通过、五次错答计数到
/// Locked（旧字段类型 tokio::sync::Mutex 毒不了，本测试对它连编译都过不
/// 去——这正是 R2 的红）。
#[test]
fn a_poisoned_limiter_still_verifies_and_counts() {
    let dir = tempdir().expect("测试：临时目录");
    let (code, record) = auth_ui::generate_temp_code().expect("测试：生成临时验证码");
    let auth = Arc::new(auth_ui::AuthState::new(
        record,
        code,
        empty_limiter(),
        test_id(12),
        now_unix_ms(),
    ));
    // 持锁时 panic，把锁毒化。
    let for_poison = Arc::clone(&auth);
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = for_poison.limiter.lock().expect("测试：先拿到锁");
        panic!("测试：故意毒化限流表");
    }));
    assert!(poisoned.is_err(), "毒化必须真的发生");

    // 之后：一次对答照常通过（锁取回内部值，不吞对答）。
    let verifier = verifier_for(&auth, None, dir.path());
    let remote = test_id(13);
    let salt = read_salt(&auth);
    let plain = read_temp_code(&auth);
    let good = proof_for(
        plain.as_str(),
        salt,
        [1u8; 32],
        [2u8; 16],
        &remote,
        &auth.controlled,
    );
    assert!(
        verifier
            .verify(&remote, &[1u8; 32], &[2u8; 16], &good)
            .is_ok(),
        "毒化后的锁必须取回内部值：对答照常通过"
    );
    // 五次错答照常计数到 Locked（与既有节奏一致：第五次锁定）。
    for attempt in 0..5u32 {
        let wrong = proof_for(
            "not-the-code",
            salt,
            [3u8; 32],
            [4u8; 16],
            &remote,
            &auth.controlled,
        );
        let result = verifier.verify(&remote, &[3u8; 32], &[4u8; 16], &wrong);
        if attempt < 4 {
            assert!(
                matches!(result, Err(PasswordAttemptError::Wrong)),
                "第 {} 次错答应报 Wrong",
                attempt + 1
            );
        } else {
            assert!(
                matches!(result, Err(PasswordAttemptError::Locked(_))),
                "第五次错答必须触发锁定"
            );
        }
    }
}

// ===========================================================================
// Task 10：目录与按 ID 连接的无头测试——FakeDirectory，无网络、无窗口。
// ===========================================================================

/// 心跳循环的外界：只防挂起。
const PRESENCE_BOUND: Duration = Duration::from_secs(10);
/// 注入的心跳周期（真实产品是 30 s；这里压到 50 ms 让计数长起来）。
const HEARTBEAT: Duration = Duration::from_millis(50);

/// connect() 输入的形态分发（Task 10）：`YQ1.` 前缀是票据、恰好 9 位数字
/// 是短 ID、带点的地址当局域网，其余不认。
#[test]
fn classify_dispatches_three_forms() {
    assert_eq!(classify_target("YQ1.abcd"), TargetKind::Ticket);
    assert_eq!(classify_target(" 293874622 "), TargetKind::ShortId);
    assert_eq!(classify_target("192.168.1.20"), TargetKind::LanAddress);
    assert_eq!(classify_target("abc"), TargetKind::Invalid);
    assert_eq!(classify_target(""), TargetKind::Invalid);
}

/// 收事件回调的收集器（run_presence 与注册共用）。
type EventSink = Arc<StdMutex<Vec<PresenceEvent>>>;

fn event_sink() -> (EventSink, Arc<dyn Fn(PresenceEvent) + Send + Sync>) {
    let sink: EventSink = Arc::default();
    let keep = Arc::clone(&sink);
    let on_event = Arc::new(move |event: PresenceEvent| {
        keep.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
    });
    (sink, on_event)
}

fn sink_events(sink: &EventSink) -> Vec<PresenceEvent> {
    sink.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// 在线心跳（Task 10）：`run_presence` 对 fake 跑注入的 50 ms 心跳周期，
/// publish 调用计数随 tick 增长；注册把 9 位短 ID 写回 settings.json 并交
/// 给回调；shutdown 后循环退出。
#[tokio::test]
async fn presence_publishes_on_addr_change() {
    let dir = tempdir().expect("测试：临时目录");
    let settings = SettingsStore::open(dir.path()).expect("测试：打开设置存储");
    let fake = Arc::new(FakeDirectory::new());
    let directory: Arc<dyn Directory> = fake.clone();
    let secret = SecretKey::generate();
    let handle = DirectoryHandle {
        dir: directory,
        secret: secret.clone(),
    };
    let endpoint = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().expect("测试：解析回环地址")),
        accept: false,
        ..Default::default()
    })
    .await
    .expect("测试：绑定端点");
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (sink, on_event) = event_sink();

    let task = tokio::spawn(settings_ui::run_presence_with_period(
        handle,
        endpoint.endpoint,
        settings,
        shutdown_rx,
        HEARTBEAT,
        on_event,
    ));

    // publish 计数随 tick 增长（外界只防挂起）。
    timeout(PRESENCE_BOUND, async {
        while fake.publish_count() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("心跳没有在外界内跑起来");

    // 注册：9 位短 ID、写回 settings.json 缓存、回调里有 Registered。
    let short_id = fake.short_id_of(&secret).expect("本机没有注册进 fake");
    assert_eq!(short_id.len(), 9, "短 ID 必须 9 位");
    assert!(
        short_id.bytes().all(|byte| byte.is_ascii_digit()),
        "短 ID 必须全数字"
    );
    let cached = SettingsStore::open(dir.path())
        .expect("测试：重开设置存储")
        .load()
        .expect("测试：读回 settings.json")
        .short_id;
    assert_eq!(
        cached.as_deref(),
        Some(short_id.as_str()),
        "注册短 ID 必须写回 settings.json"
    );
    assert!(
        sink_events(&sink)
            .iter()
            .any(|event| matches!(event, PresenceEvent::Registered { .. })),
        "回调里必须交出 Registered"
    );

    // shutdown 后循环退出。
    shutdown_tx.send(true).expect("测试：发送 shutdown");
    timeout(PRESENCE_BOUND, task)
        .await
        .expect("心跳循环没有在 shutdown 后的外界内退出")
        .expect("心跳任务 panic 了");
}

/// 离线/未知的 lookup 写提示（Task 10）：connect 分发对离线对端写「对方
/// 不在线」、对未知短 ID 写「未找到设备」，两种都不拨号。
#[tokio::test]
async fn lookup_offline_writes_the_hint() {
    let secret = SecretKey::generate();
    let fake = FakeDirectory::new();
    // 注册一台“对方设备”，再把它标成离线。
    fake.register(&secret, "对端", "windows", "")
        .await
        .expect("测试：注册对端");
    let short_id = fake.short_id_of(&secret).expect("测试：对端短 ID");
    fake.set_offline(&secret);
    let directory: Arc<dyn Directory> = Arc::new(fake);

    let hints: StdMutex<Vec<String>> = StdMutex::new(Vec::new());
    {
        let keep = &hints;
        let mut hint = |text: String| {
            keep.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(text)
        };
        let resolved = settings_ui::resolve_directory_target(
            directory.as_ref(),
            &secret,
            &short_id,
            None,
            &mut hint,
        )
        .await;
        assert!(resolved.is_none(), "离线的对端不能拨号");
    }
    let seen = hints
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .last()
        .cloned()
        .unwrap_or_default();
    assert!(
        seen.contains("对方不在线"),
        "提示必须含「对方不在线」，实际是别的文案"
    );

    // 未知的短 ID：未找到设备，同样不拨号。
    let hints: StdMutex<Vec<String>> = StdMutex::new(Vec::new());
    {
        let keep = &hints;
        let mut hint = |text: String| {
            keep.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(text)
        };
        let resolved = settings_ui::resolve_directory_target(
            directory.as_ref(),
            &secret,
            "999999999",
            None,
            &mut hint,
        )
        .await;
        assert!(resolved.is_none(), "未知短 ID 不能拨号");
    }
    let seen = hints
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .last()
        .cloned()
        .unwrap_or_default();
    assert!(
        seen.contains("未找到设备"),
        "提示必须含「未找到设备」，实际是别的文案"
    );
}

/// 注册被拒（401）写合并文案（Task 10 / Review Focus 7 的客户端面）：
/// 不区分是码错还是设备不存在，settings.json 里也不留短 ID。
#[tokio::test]
async fn registration_refusal_writes_the_combined_hint() {
    let dir = tempdir().expect("测试：临时目录");
    let settings = SettingsStore::open(dir.path()).expect("测试：打开设置存储");
    let secret = SecretKey::generate();
    let fake = Arc::new(FakeDirectory::new().with_registration_code("正确的注册码"));
    let directory: Arc<dyn Directory> = fake.clone();
    let (sink, _on_event) = event_sink();
    let keep = Arc::clone(&sink);
    let on_event = move |event: PresenceEvent| {
        keep.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
    };

    let refused = settings_ui::register_self(
        directory.as_ref(),
        &secret,
        "本机",
        "错的注册码",
        &settings,
        &on_event,
    )
    .await;
    assert!(refused.is_err(), "错的注册码必须被拒");
    assert!(
        sink_events(&sink)
            .iter()
            .any(|event| matches!(event, PresenceEvent::Refused)),
        "被拒必须交出 Refused 事件"
    );
    // 合并文案：一个固定句子，不区分具体原因（码错 / 没有这台设备）。
    assert_eq!(
        settings_ui::REGISTRATION_REFUSED_HINT,
        "服务器拒绝了注册：检查服务器地址与注册码"
    );
    // 失败的注册不缓存短 ID。
    assert!(
        settings
            .load()
            .expect("测试：读回 settings.json")
            .short_id
            .is_none(),
        "被拒的注册不得写回短 ID"
    );
}

// ===========================================================================
// F1/R1（Task 9 评审）：自动接受（--auto-accept view|control）必须仍然要求
// 票据令牌——持本机签发的有效票据的控制器拿到自动权限；错令牌与全零令牌
// （无票）的控制器按 BadToken 拒绝——旧路径 hello_verdict 的可观察行为。
// ===========================================================================

/// 阶梯回合的外界：只防挂起，不当速度断言。
const LADDER_BOUND: Duration = Duration::from_secs(15);
/// 拨号的外界。
const DIAL_BOUND: Duration = Duration::from_secs(10);
/// 整条测试的外界。
const F1_BOUND: Duration = Duration::from_secs(40);
/// 账本里那张票的有效期。
const TOKEN_TTL_MS: u64 = 60_000;

/// 被控端要串流的画面（尺寸任意：握手只对编解码器）。
fn f1_offer() -> VideoOffer {
    VideoOffer {
        display: yq_core::protocol::DisplayInfo {
            display_id: 0,
            width: 640,
            height: 480,
        },
        codec: Codec::H264,
        width: 640,
        height: 480,
    }
}

/// 一对回环端点（127.0.0.1:0）：被控端接受、主控端拨号。两个句柄都要活到
/// 测试结束——最后一个句柄 dropping 会关掉端点和它上面的每条连接。
async fn f1_ends() -> (
    yq_core::transport::NodeEndpoint,
    yq_core::transport::NodeEndpoint,
) {
    let controlled = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().expect("测试：解析回环地址")),
        accept: true,
        ..Default::default()
    })
    .await
    .expect("测试：绑定被控端");
    let peer = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().expect("测试：解析回环地址")),
        ..Default::default()
    })
    .await
    .expect("测试：绑定主控端");
    (controlled, peer)
}

/// 自动接受装配的接受回合（注入短外界）。
async fn f1_accept(
    controlled: &yq_core::transport::NodeEndpoint,
    tokens: TicketTokens,
    wish: u8,
) -> Result<AcceptOutcome, yq_core::transport::controlled::AcceptError> {
    accept_controller_auth_within(
        controlled,
        f1_offer(),
        false,
        tokens,
        auth_ui::auto_accept_hooks(wish),
        LADDER_BOUND,
        LADDER_BOUND,
        our_features(),
    )
    .await
}

/// 票据路径的拨号（注入短外界）。
async fn f1_dial_ticket(
    peer: &yq_core::transport::NodeEndpoint,
    controlled_addr: EndpointAddr,
    token: [u8; 32],
    caps: &Capabilities,
) -> Result<yq_core::transport::controller::ControllerSession, ConnectError> {
    let ticket = new_ticket(controlled_addr, token, Duration::from_millis(TOKEN_TTL_MS))
        .expect("测试：造票据");
    timeout(
        DIAL_BOUND,
        connect_controller_within(
            peer,
            &ticket,
            caps.clone(),
            permission::CONTROL,
            None,
            DIAL_BOUND,
            DIAL_BOUND,
            || {},
            our_features(),
        ),
    )
    .await
    .expect("票据拨号没有在外界内完成")
}

/// 无票路径的拨号（`connect_controller_addr` 的 Hello 令牌是全零）。
async fn f1_dial_addr(
    peer: &yq_core::transport::NodeEndpoint,
    controlled_addr: EndpointAddr,
    caps: &Capabilities,
) -> Result<yq_core::transport::controller::ControllerSession, ConnectError> {
    timeout(
        DIAL_BOUND,
        yq_core::transport::controller::connect_controller_addr(
            peer,
            &controlled_addr,
            caps.clone(),
            permission::CONTROL,
            None,
            None,
            || {},
            our_features(),
        ),
    )
    .await
    .expect("无票拨号没有在外界内完成")
}

/// 自动接受只认票据（评审 F1/R1）：Control 档给持有效票据的对端 CONTROL、
/// View 档给 VIEW；错令牌与全零令牌（无票的地址路径）一律按 BadToken
/// 拒绝——被控端的接受回合同样按拒绝收尾。
#[tokio::test]
async fn auto_accept_grants_only_with_a_ticket() {
    tokio::time::timeout(F1_BOUND, async {
        let (controlled, peer) = f1_ends().await;
        let caps = Capabilities {
            codecs: vec![Codec::H264.as_u8()],
            max_width: 3840,
            max_height: 2160,
        };
        // 本机签发过的令牌：账本里只有它；「错令牌」是另一个谁都没签过的。
        let valid_token = [7u8; 32];
        let wrong_token = [9u8; 32];
        let tokens = TicketTokens::default();
        tokens.insert(valid_token, now_unix_ms() + TOKEN_TTL_MS);

        // —— 一、Control 档：有效票据 → CONTROL。——
        let accept = {
            let controlled = controlled.clone();
            let tokens = tokens.clone();
            tokio::spawn(async move { f1_accept(&controlled, tokens, permission::CONTROL).await })
        };
        let session = f1_dial_ticket(&peer, controlled.addr.clone(), valid_token, &caps)
            .await
            .expect("测试：有效票据的连接失败");
        assert_eq!(
            session.permission(),
            permission::CONTROL,
            "自动接受必须给持有效票据的对端 CONTROL"
        );
        let outcome = accept
            .await
            .expect("测试：接受任务panic了")
            .expect("测试：接受回合失败");
        assert!(
            matches!(outcome, AcceptOutcome::Session(_)),
            "有效票据的接受必须是会话，实际 {outcome:?}"
        );

        // —— 二、View 档：有效票据 → VIEW（镜像）。——
        let accept = {
            let controlled = controlled.clone();
            let tokens = tokens.clone();
            tokio::spawn(async move { f1_accept(&controlled, tokens, permission::VIEW).await })
        };
        let session = f1_dial_ticket(&peer, controlled.addr.clone(), valid_token, &caps)
            .await
            .expect("测试：有效票据的连接失败");
        assert_eq!(
            session.permission(),
            permission::VIEW,
            "View 档的自动接受必须只给 VIEW"
        );
        let outcome = accept
            .await
            .expect("测试：接受任务panic了")
            .expect("测试：接受回合失败");
        assert!(
            matches!(outcome, AcceptOutcome::Session(_)),
            "有效票据的接受必须是会话，实际 {outcome:?}"
        );

        // —— 三、错令牌：BadToken 拒绝。——
        let accept = {
            let controlled = controlled.clone();
            let tokens = tokens.clone();
            tokio::spawn(async move { f1_accept(&controlled, tokens, permission::CONTROL).await })
        };
        let dial = f1_dial_ticket(&peer, controlled.addr.clone(), wrong_token, &caps).await;
        assert!(
            matches!(dial, Err(ConnectError::Rejected(RejectReason::BadToken))),
            "错令牌的控制器必须按 BadToken 被拒，实际 {dial:?}"
        );
        let outcome = accept
            .await
            .expect("测试：接受任务panic了")
            .expect("测试：接受回合失败");
        assert!(
            matches!(outcome, AcceptOutcome::Rejected(RejectReason::BadToken)),
            "被控端对错令牌的接受必须按 BadToken 拒绝收尾，实际 {outcome:?}"
        );

        // —— 四、全零令牌（无票的地址路径）：BadToken 拒绝。——
        let accept = {
            let controlled = controlled.clone();
            tokio::spawn(async move { f1_accept(&controlled, tokens, permission::CONTROL).await })
        };
        let dial = f1_dial_addr(&peer, controlled.addr.clone(), &caps).await;
        assert!(
            matches!(dial, Err(ConnectError::Rejected(RejectReason::BadToken))),
            "无票的控制器必须按 BadToken 被拒，实际 {dial:?}"
        );
        let outcome = accept
            .await
            .expect("测试：接受任务panic了")
            .expect("测试：接受回合失败");
        assert!(
            matches!(outcome, AcceptOutcome::Rejected(RejectReason::BadToken)),
            "被控端对无票对端的接受必须按 BadToken 拒绝收尾，实际 {outcome:?}"
        );
    })
    .await
    .expect("F1 回归测试没有在外界内完成");
}
