//! 授权装配的无头测试（计划 Task 9）：只测 `auth_ui` 的装配逻辑，不开窗
//! （窗口断言归外壳的 `ui_snapshots`）。纪律：临时验证码的明文是本机运行
//! 秘密——不打印、不进断言消息；两份 `PasswordRecord` 不用 `==` 比较
//! （评审规则：derive 的比较非常数时间），改比公开的盐；数据目录全用
//! 临时目录，不碰用户真实数据；不碰网络。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use iroh::{EndpointAddr, SecretKey};
use tempfile::tempdir;
use tokio::time::timeout;

use yq_app_desktop::auth_ui;
use yq_app_desktop::controlled;
use yq_app_desktop::controller::{ControllerDeps, TargetKind, classify_target};
use yq_app_desktop::settings_ui;
use yq_app_desktop::settings_ui::{DirectoryHandle, PresenceEvent};
use yq_core::auth::{
    FailureEntry, GraceTrust, PasswordRecord, RateLimitConfig, RateLimiterState, compute_proof,
    proof_key,
};
use yq_core::directory::{Directory, FakeDirectory};
use yq_core::protocol::{Capabilities, Codec, RejectReason, our_features, permission};
use yq_core::settings::{
    AuthStateFile, CodeRefresh, PasswordFile, PasswordStoreFile, SettingsFile, SettingsStore,
    TrustedDevices,
};
use yq_core::ticket::new_ticket;
use yq_core::transport::controlled::PasswordAttemptError;
use yq_core::transport::controlled::{
    AcceptOutcome, ConnectRequest, Decision, TicketTokens, VideoOffer,
    accept_controller_auth_within,
};
use yq_core::transport::controller::{
    ConnectError, PasswordInput, connect_controller_addr, connect_controller_within,
};
use yq_core::transport::keys::NodeKey;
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

/// 装一个验证器：临时码 + 可选固定密码 + 限流落盘到给定目录（既有测试的
/// 装配都是单步模式：证明过即授予，不要求弹窗——Task 11 的 dual 参数）。
fn verifier_for(
    auth: &Arc<auth_ui::AuthState>,
    fixed: Option<PasswordRecord>,
    dir: &Path,
) -> Arc<dyn yq_core::transport::controlled::PasswordVerifier> {
    auth_ui::password_verifier(Arc::clone(auth), fixed, dir.to_path_buf(), false)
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

/// R-2A-13 的应用半边（红钉）：验证器的限流快照落盘必须带着限流器自己的
/// 配置（`save_with_config(.., limiter.config())`）——一条比默认窗口（10
/// 分钟）老、但还在自定义长窗口（20 分钟）里的失败计数是重启前的部分计
/// 数，再来几次就锁；用自定义配置的限流器恢复它之后，一次新的错答落盘时
/// 必须保住它，计数接得上（1+1=2，窗口起点还是老失败）。修正前的 save
/// 按默认窗口剪枝：老条目在写盘那一刻被剪掉，盘上根本没有这个对端的条
/// 目——红。
#[tokio::test]
async fn the_verifier_snapshot_save_honours_the_limiter_s_own_window() {
    timeout(ARGON_BOUND, async {
        let dir = tempdir().expect("测试：临时目录");
        let (code, record) = auth_ui::generate_temp_code().expect("测试：生成临时验证码");
        let remote = test_id(9);
        let remote_key = serde_json::to_string(&remote).expect("测试：序列化对端 id");
        let now = now_unix_ms();
        // 11 分钟前的一次失败：默认窗口（10 分钟）已过、自定义窗口（20
        // 分钟）还活着；没有锁定。
        let aged = FailureEntry {
            count: 1,
            first_unix_ms: now - 11 * 60_000,
            locked_until_unix_ms: 0,
        };
        let custom = RateLimitConfig {
            window: Duration::from_secs(20 * 60),
            ..RateLimitConfig::default()
        };
        let limiter =
            RateLimiterState::restore(BTreeMap::from([(remote_key.clone(), aged)]), custom);
        let auth = Arc::new(auth_ui::AuthState::new(
            record,
            code,
            limiter,
            test_id(7),
            now_unix_ms(),
        ));
        let verifier = verifier_for(&auth, None, dir.path());
        // 一次错答：限流器按自己的窗口保住老条目、计数到 2，然后快照落盘。
        let salt = read_salt(&auth);
        let wrong = proof_for(
            "guessing-1",
            salt,
            [9u8; 32],
            [4u8; 16],
            &remote,
            &auth.controlled,
        );
        let result = verifier.verify(&remote, &[9u8; 32], &[4u8; 16], &wrong);
        assert!(
            matches!(result, Err(PasswordAttemptError::Wrong)),
            "一次错答应报 Wrong，实际 {result:?}"
        );
        // 读回：部分计数必须跨过这次落盘连续（count 2，窗口起点是老失败
        // 的时刻）——只有 save 用了限流器自己的窗口才做得到。
        let entries = AuthStateFile::open(dir.path())
            .expect("测试：打开 auth_state 存储")
            .load()
            .expect("测试：读回 auth_state.json");
        let entry = entries
            .get(&remote_key)
            .expect("自定义窗口下的部分计数必须在盘上（默认窗口的剪枝会把它剪掉）");
        assert_eq!(
            entry.count, 2,
            "老计数必须连着新失败（1+1）；按默认窗口剪枝会只剩新的 1 次"
        );
        assert_eq!(
            entry.first_unix_ms,
            now - 11 * 60_000,
            "失败窗口的起点必须是 11 分钟前那次失败"
        );
    })
    .await
    .expect("R-2A-13 应用半边的测试没有在外界内完成");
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

/// IPv6 字面量是局域网地址（裁决 R-2A-21 的应用半边）：裸写、方括号、方
/// 括号带端口都进 LAN——「有点才当局域网」的旧规则把没有点的 `fe80::1`
/// 判成不认；裸主机名（不带点）仍然不认。红钉：旧分类里这三条 IPv6 全
/// 是 Invalid。
#[test]
fn an_ipv6_literal_classifies_as_a_lan_address() {
    assert_eq!(classify_target("fe80::1"), TargetKind::LanAddress);
    assert_eq!(classify_target(" 2001:db8::10 "), TargetKind::LanAddress);
    assert_eq!(classify_target("[fe80::1]"), TargetKind::LanAddress);
    assert_eq!(
        classify_target("[2001:db8::10]:48123"),
        TargetKind::LanAddress
    );
    // 裸主机名（没有点、不是地址）与空串照旧不认；点规则不受影响。
    assert_eq!(classify_target("桌面机"), TargetKind::Invalid);
    assert_eq!(classify_target(""), TargetKind::Invalid);
    assert_eq!(classify_target("my.host"), TargetKind::LanAddress);
}

/// 评审 N-T10-3 的回归钉（修正轮里控制器读代码时发现）：分发半边的目录预
/// 解析只能**借**依赖里的目录句柄——流程（`controller_flow` 第 1 步）自己还
/// 要再 lookup 一次，句柄必须原样留在交给流程的依赖里。第一次实现把它
/// `take()` 走了：每一场按设备 ID 的连接都会在流程的第 1 步栽在「还没有配
/// 置服务器」上，而这条路径没有无头测试（评审 S-T10-2）。钉：预解析之后
/// 依赖里的目录句柄还在；查不到的短 ID 写提示、不起发起。
#[tokio::test]
async fn the_short_id_pre_resolution_leaves_the_directory_handle_in_the_deps() {
    timeout(F1_BOUND, async {
        let fake = Arc::new(FakeDirectory::new());
        let secret = SecretKey::generate();
        let deps = ControllerDeps {
            node_key: NodeKey {
                key: secret.clone(),
                replaced_unreadable: false,
            },
            pins: None,
            directory: Some(DirectoryHandle {
                dir: fake.clone(),
                secret,
            }),
            settings: SettingsFile::default(),
        };
        let mut hints: Vec<String> = Vec::new();
        // 没有注册进 fake 的短 ID：查不到 → 提示已写、不起发起。
        let resolved =
            controlled::resolve_short_id(&deps, "000000000", None, &mut |text| hints.push(text))
                .await;
        assert!(resolved.is_none(), "查不到的短 ID 不起发起");
        assert!(!hints.is_empty(), "查不到的短 ID 要给提示");
        assert!(
            deps.directory.is_some(),
            "预解析之后目录句柄必须还在依赖里——流程还要靠它再 lookup 一次"
        );
    })
    .await
    .expect("N-T10-3 回归钉没有在外界内完成");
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

/// 关门期间的应客回合（Task 9 评审 S1 的分支；Task 11 评审留给修复波的无
/// 头钉子）：允许开关关着时到达的连接在 Hello 之后立刻被答 Busy 并收线
/// ——阶梯与提示档都不跑：主控端吃到 `ConnectError::Busy`，被控端的回合
/// 给 `AcceptOutcome::Busy`。产品的关门臂（flow 的 select）经 accept_round
/// 的 busy 路径走的就是 `controlled::accept_busy_round` 这颗芯。绿钉：行
/// 为是 Task 9 修好的，这里钉的是它在无头套件里第一次真的跑起来。
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_gate_answers_busy_right_after_the_hello() {
    timeout(F1_BOUND, async {
        let (controlled, peer) = f1_ends().await;
        let round = tokio::spawn({
            let controlled = controlled.clone();
            async move {
                controlled::accept_busy_round(
                    &controlled,
                    f1_offer(),
                    TicketTokens::default(),
                    auth_ui::auto_accept_hooks(permission::CONTROL),
                )
                .await
            }
        });
        // 无票的地址路径拨号：Hello 一出去就该吃到 Busy（阶梯从未跑）。
        let caps = Capabilities {
            codecs: vec![Codec::H264.as_u8()],
            max_width: 3840,
            max_height: 2160,
        };
        let dial = f1_dial_addr(&peer, controlled.addr.clone(), &caps).await;
        let error = match dial {
            Err(error) => error,
            Ok(_) => panic!("关着门的拨号必须失败，实际建立了会话"),
        };
        assert!(
            matches!(error, ConnectError::Busy),
            "关门的拨号必须吃到 Busy，实际：{error}"
        );
        // 被控端的回合照实给出 Busy 结果（Hello 之后收线）。
        let answered = round.await.expect("测试：关门回合任务 panic 了");
        assert!(
            matches!(answered, Ok(AcceptOutcome::Busy)),
            "关门回合必须给 Busy，实际 {answered:?}"
        );
    })
    .await
    .expect("关门回合测试没有在外界内完成");
}

// ===========================================================================
// Task 11：设置 › 安全（auth_mode 三布尔 + 换新策略）、访问密码的记录落盘、
// 可信设备名单与提示的信任复选框、双重验证的装配。全部无头：临时目录、
// 回环端点、假目录、每个 await 有界。
// ===========================================================================

/// 安全设置的三档模式与换新策略存/读（settings.json + password.json 同
/// Task 10 的服务器地址与注册码走同一个 store）：默认值、存读一致、
/// save_security 不动同 store 里的网络字段，也不丢已设的访问密码记录。
#[test]
fn security_settings_round_trip() {
    let dir = tempdir().expect("测试：临时目录");
    let settings = SettingsStore::open(dir.path()).expect("测试：打开设置存储");
    let passwords = PasswordStoreFile::open(dir.path()).expect("测试：打开 password 存储");

    // 全新存储的默认：验证码连接与免密连接开着、双重验证关着、每次被控后
    // 换新（serde 默认与 SettingsFile::default 同值——旧 settings.json 没
    // 有这些字段，读出来就是今天的装配行为）。
    let defaults = settings_ui::load_security(&settings, &passwords);
    assert!(defaults.code, "默认：验证码连接开着");
    assert!(defaults.prompt, "默认：免密连接开着");
    assert!(!defaults.dual, "默认：双重验证关着");
    assert_eq!(defaults.refresh, CodeRefresh::AfterSession);

    // Task 10 的设置 › 网络：同一个 store 先存服务器地址与注册码。
    settings_ui::save_network(&settings, "http://192.168.1.10:8710", "reg-code-9")
        .expect("测试：保存网络设置");
    // 已设的访问密码记录（save_security 之后必须原样保留）。
    let fixed = PasswordRecord::new_fixed(FIXED_CODE).expect("测试：固定密码记录");
    let fixed_salt = fixed.salt;
    PasswordStoreFile::open(dir.path())
        .expect("测试：打开 password 存储")
        .save(&PasswordFile {
            fixed: Some(fixed),
            refresh: Some(CodeRefresh::Never),
        })
        .expect("测试：保存 password 存储");

    // 安全设置存/读一致。
    let saved = settings_ui::SecuritySettings {
        code: false,
        prompt: true,
        dual: true,
        refresh: CodeRefresh::Daily,
    };
    settings_ui::save_security(&settings, &passwords, saved.clone()).expect("测试：保存安全设置");
    let loaded = settings_ui::load_security(&settings, &passwords);
    assert_eq!(loaded, saved, "安全设置必须原样读回");
    assert_eq!(
        PasswordStoreFile::open(dir.path())
            .expect("测试：重开 password 存储")
            .load()
            .expect("测试：读回 password.json")
            .refresh,
        Some(CodeRefresh::Daily),
        "换新策略的单一事实源在 password.json"
    );

    // 同一个 store 里的网络字段原样（读回）。
    let file = settings.load().expect("测试：读回 settings.json");
    assert_eq!(file.server_url, "http://192.168.1.10:8710");
    assert_eq!(file.registration_code, "reg-code-9");

    // 已设的访问密码记录在 save_security 之后原样（按公开的盐比，不比 `==`）。
    let kept = PasswordStoreFile::open(dir.path())
        .expect("测试：重开 password 存储")
        .load()
        .expect("测试：读回 password.json")
        .fixed
        .expect("访问密码记录不得被 save_security 丢掉");
    assert_eq!(kept.salt, fixed_salt, "记录被换新了：save_security 越权");
}

/// 双重验证（dual）：答对验证码的连接仍收到 `Authorizing`——提示回调被调，
/// 同意才 `Welcome`；提示拒绝则整条连接按拒绝收场（两步缺一不可）。
#[tokio::test]
async fn dual_mode_requires_both_steps() {
    timeout(ARGON_BOUND, async {
        let dir = tempdir().expect("测试：临时目录");
        // 一对回环端点跑两轮：验证器转录绑定的是这头被控端的真 id
        // （`controlled.addr.id`，产品装配喂的就是它）。
        let (controlled, peer) = f1_ends().await;
        let (code, record) = auth_ui::generate_temp_code().expect("测试：生成临时验证码");
        let auth = Arc::new(auth_ui::AuthState::new(
            record,
            code,
            empty_limiter(),
            controlled.addr.id,
            now_unix_ms(),
        ));
        // 明文只进拨号载体（PasswordInput 的 Debug 打 <redacted>），不进消息。
        let temp_plain = read_temp_code(&auth);
        let verifier =
            auth_ui::password_verifier(Arc::clone(&auth), None, dir.path().to_path_buf(), true);
        let trusted = Arc::new(TrustedDevices::open(dir.path()).expect("测试：可信名单"));
        let grace = Arc::new(GraceTrust::new());
        let security = settings_ui::SecuritySettings {
            code: true,
            prompt: true,
            dual: true,
            refresh: CodeRefresh::AfterSession,
        };
        let trust_flag = Arc::new(AtomicBool::new(false));
        let caps = Capabilities {
            codecs: vec![Codec::H264.as_u8()],
            max_width: 3840,
            max_height: 2160,
        };
        let prompts = Arc::new(AtomicUsize::new(0));

        // —— 第一轮：验证码答对 + 提示同意 → 会话，控制器看到 Authorizing ——
        {
            let prompts_round = Arc::clone(&prompts);
            let consents = Arc::new(AtomicBool::new(true));
            let hooks = controlled::build_security_hooks(
                &security,
                auth_ui::trusted_closure(Arc::clone(&trusted), Arc::clone(&grace)),
                Some(Arc::clone(&verifier)),
                dir.path().to_path_buf(),
                Arc::clone(&trust_flag),
                move |_request: ConnectRequest| {
                    prompts_round.fetch_add(1, Ordering::Relaxed);
                    let consent = consents.load(Ordering::Relaxed);
                    Box::pin(async move {
                        if consent {
                            Decision::Allow(permission::CONTROL)
                        } else {
                            Decision::Reject(RejectReason::Unauthorized)
                        }
                    })
                        as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
                },
            );
            let tokens = TicketTokens::default();
            let accept = {
                let controlled = controlled.clone();
                tokio::spawn(async move {
                    accept_controller_auth_within(
                        &controlled,
                        f1_offer(),
                        false,
                        tokens,
                        hooks,
                        LADDER_BOUND,
                        LADDER_BOUND,
                        our_features(),
                    )
                    .await
                })
            };
            let authorizing = Arc::new(AtomicUsize::new(0));
            let auth_count = Arc::clone(&authorizing);
            let password = PasswordInput::new(temp_plain.clone());
            let session = timeout(
                DIAL_BOUND,
                connect_controller_addr(
                    &peer,
                    &controlled.addr,
                    caps.clone(),
                    permission::CONTROL,
                    None,
                    Some(&password),
                    move || {
                        auth_count.fetch_add(1, Ordering::Relaxed);
                    },
                    our_features(),
                ),
            )
            .await
            .expect("拨号没有在界内完成")
            .expect("测试：双重验证（同意）的连接失败");
            assert_eq!(
                session.permission(),
                permission::CONTROL,
                "同意后的会话授予所请求的权限"
            );
            let outcome = accept
                .await
                .expect("测试：接受任务 panic 了")
                .expect("测试：接受回合失败");
            assert!(
                matches!(outcome, AcceptOutcome::Session(_)),
                "双重验证（同意）必须给出会话，实际 {outcome:?}"
            );
            assert_eq!(
                prompts.load(Ordering::Relaxed),
                1,
                "dual 必须在验证码答对之后仍调用提示回调"
            );
            assert!(
                authorizing.load(Ordering::Relaxed) >= 1,
                "控制器必须看到 Authorizing（验证码答对也要先过弹窗）"
            );
        }

        // —— 第二轮：验证码答对 + 提示拒绝 → 整条连接按拒绝收场 ——
        {
            let prompts_round = Arc::clone(&prompts);
            let consents = Arc::new(AtomicBool::new(false));
            let hooks = controlled::build_security_hooks(
                &security,
                auth_ui::trusted_closure(Arc::clone(&trusted), Arc::clone(&grace)),
                Some(Arc::clone(&verifier)),
                dir.path().to_path_buf(),
                Arc::clone(&trust_flag),
                move |_request: ConnectRequest| {
                    prompts_round.fetch_add(1, Ordering::Relaxed);
                    let consent = consents.load(Ordering::Relaxed);
                    Box::pin(async move {
                        if consent {
                            Decision::Allow(permission::CONTROL)
                        } else {
                            Decision::Reject(RejectReason::Unauthorized)
                        }
                    })
                        as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
                },
            );
            let tokens = TicketTokens::default();
            let accept = {
                let controlled = controlled.clone();
                tokio::spawn(async move {
                    accept_controller_auth_within(
                        &controlled,
                        f1_offer(),
                        false,
                        tokens,
                        hooks,
                        LADDER_BOUND,
                        LADDER_BOUND,
                        our_features(),
                    )
                    .await
                })
            };
            let password = PasswordInput::new(temp_plain.clone());
            let dial = timeout(
                DIAL_BOUND,
                connect_controller_addr(
                    &peer,
                    &controlled.addr,
                    caps.clone(),
                    permission::CONTROL,
                    None,
                    Some(&password),
                    || {},
                    our_features(),
                ),
            )
            .await
            .expect("拨号没有在界内完成");
            assert!(
                matches!(
                    dial,
                    Err(ConnectError::Rejected(RejectReason::Unauthorized))
                ),
                "验证码答对、提示拒绝：整条连接必须按拒绝收场，实际 {dial:?}"
            );
            let outcome = accept
                .await
                .expect("测试：接受任务 panic 了")
                .expect("测试：接受回合失败");
            assert!(
                matches!(outcome, AcceptOutcome::Rejected(RejectReason::Unauthorized)),
                "被控端必须按拒绝收尾，实际 {outcome:?}"
            );
        }
        assert_eq!(
            prompts.load(Ordering::Relaxed),
            2,
            "两轮各调一次提示回调，一次都不能少"
        );
    })
    .await
    .expect("双重验证的两轮没有在外界内完成");
}

/// 提示同意 + 勾选信任 → 名单多一条、permission = 实际授予的（请求控制、
/// 仅答观看 → 存的是钳制后的 VIEW）；不勾 → 不进名单。
#[tokio::test]
async fn trust_checkbox_adds_the_peer() {
    // 免密连接开着、验证码连接关着：陌生对端直达提示档（有码时错码的对端
    // 在挑战档就被拒，到不了提示——那是 Task 4 的既有行为）。
    let dir = tempdir().expect("测试：临时目录");
    let trusted = Arc::new(TrustedDevices::open(dir.path()).expect("测试：可信名单"));
    let grace = Arc::new(GraceTrust::new());
    let security = settings_ui::SecuritySettings {
        code: false,
        prompt: true,
        dual: false,
        refresh: CodeRefresh::AfterSession,
    };
    let trust_flag = Arc::new(AtomicBool::new(false));
    let caps = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };

    // 一轮：对端拨号（无票据无码），提示按勾选与答案作答，返回（会话，
    // 拨号端的节点 id——信任按它记；会话的 remote_id 是被控端那一头）。
    async fn prompt_round(
        security: &settings_ui::SecuritySettings,
        trusted: &Arc<TrustedDevices>,
        grace: &Arc<GraceTrust>,
        store_dir: PathBuf,
        trust_flag: &Arc<AtomicBool>,
        caps: &Capabilities,
        answer: Decision,
    ) -> (
        yq_core::transport::controller::ControllerSession,
        iroh::EndpointId,
    ) {
        let (controlled, peer) = f1_ends().await;
        let dialer = peer.addr.id;
        let trust = Arc::clone(trust_flag);
        let answer = answer.clone();
        let hooks = controlled::build_security_hooks(
            security,
            auth_ui::trusted_closure(Arc::clone(trusted), Arc::clone(grace)),
            None,
            store_dir,
            Arc::clone(&trust),
            move |_request: ConnectRequest| {
                // 复选框先勾上（on_trust_changed 的镜像），再答。
                trust.store(true, Ordering::Relaxed);
                let answer = answer.clone();
                Box::pin(async move { answer })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
            },
        );
        let tokens = TicketTokens::default();
        let accept = {
            let controlled = controlled.clone();
            tokio::spawn(async move {
                accept_controller_auth_within(
                    &controlled,
                    f1_offer(),
                    false,
                    tokens,
                    hooks,
                    LADDER_BOUND,
                    LADDER_BOUND,
                    our_features(),
                )
                .await
            })
        };
        let session = timeout(
            DIAL_BOUND,
            connect_controller_addr(
                &peer,
                &controlled.addr,
                caps.clone(),
                permission::CONTROL,
                None,
                None,
                || {},
                our_features(),
            ),
        )
        .await
        .expect("拨号没有在界内完成")
        .expect("测试：提示同意后的连接失败");
        let _ = accept.await.expect("测试：接受任务 panic 了");
        (session, dialer)
    }

    // 对端 A：勾选 + 允许控制 → 存 CONTROL（= 实际授予的）。
    {
        let (session, dialer) = prompt_round(
            &security,
            &trusted,
            &grace,
            dir.path().to_path_buf(),
            &trust_flag,
            &caps,
            Decision::Allow(permission::CONTROL),
        )
        .await;
        assert_eq!(
            session.permission(),
            permission::CONTROL,
            "实际授予的必须就是存的"
        );
        let list = trusted.list().expect("测试：读名单");
        assert_eq!(list.len(), 1, "勾选 + 同意必须把对端加进名单");
        let key_json = serde_json::to_string(&dialer).expect("测试：序列化对端 id");
        assert_eq!(list[0].0, key_json, "名单必须按节点公钥记");
        assert_eq!(list[0].1.permission, permission::CONTROL);
    }
    // 对端 B：勾选 + 仅允许观看（对端请求的是控制）→ 实际授予 VIEW，存 VIEW。
    {
        let (session, dialer) = prompt_round(
            &security,
            &trusted,
            &grace,
            dir.path().to_path_buf(),
            &trust_flag,
            &caps,
            Decision::Allow(permission::VIEW),
        )
        .await;
        assert_eq!(
            session.permission(),
            permission::VIEW,
            "请求控制只答观看：授予被钳到 VIEW"
        );
        let permission_stored = trusted.permission_of(&dialer).expect("测试：读名单");
        assert_eq!(
            permission_stored,
            Some(permission::VIEW),
            "存的必须是实际授予的（钳制后），不是对端要的"
        );
        let list = trusted.list().expect("测试：读名单");
        assert_eq!(list.len(), 2, "勾选的两个对端都在名单里");
        let key_json = serde_json::to_string(&dialer).expect("测试：序列化对端 id");
        assert!(
            list.iter().any(|(key, _)| key == &key_json),
            "对端 B 必须按自己的节点公钥记"
        );
    }
    // 对端 C：不勾选 → 不进名单。
    {
        trust_flag.store(false, Ordering::Relaxed);
        let (controlled, peer) = f1_ends().await;
        let hooks = controlled::build_security_hooks(
            &security,
            auth_ui::trusted_closure(Arc::clone(&trusted), Arc::clone(&grace)),
            None,
            dir.path().to_path_buf(),
            Arc::clone(&trust_flag),
            move |_request: ConnectRequest| {
                Box::pin(async { Decision::Allow(permission::CONTROL) })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
            },
        );
        let tokens = TicketTokens::default();
        let accept = {
            let controlled = controlled.clone();
            tokio::spawn(async move {
                accept_controller_auth_within(
                    &controlled,
                    f1_offer(),
                    false,
                    tokens,
                    hooks,
                    LADDER_BOUND,
                    LADDER_BOUND,
                    our_features(),
                )
                .await
            })
        };
        timeout(
            DIAL_BOUND,
            connect_controller_addr(
                &peer,
                &controlled.addr,
                caps.clone(),
                permission::CONTROL,
                None,
                None,
                || {},
                our_features(),
            ),
        )
        .await
        .expect("拨号没有在界内完成")
        .expect("测试：未勾选的对端照样能被同意");
        let _ = accept.await.expect("测试：接受任务 panic 了");
        assert_eq!(
            trusted.list().expect("测试：读名单").len(),
            2,
            "没勾选的对端不得进名单"
        );
    }
}

/// 信任按节点公钥记，不看短 ID（Review Focus 6）：同一节点重注册换了短 ID
/// 之后，经目录路径（无票据无码）照样免提示；名单条目的键是节点 id 的
/// JSON 串，不是任何短 ID；陌生节点照样弹窗（对照组）。
#[tokio::test]
async fn trust_follows_the_node_key_not_the_short_id() {
    let dir = tempdir().expect("测试：临时目录");
    let peer_secret = SecretKey::generate();
    let peer_id = peer_secret.public();

    // 同一节点两次注册（两本目录账）：短 ID 换了，节点密钥没换。第二本账
    // 先注册一台占位设备，让同一密钥拿到不同的短 ID（假件按注册序发号）。
    let fake_first = FakeDirectory::new();
    fake_first
        .register(&peer_secret, "老朋友", "windows", "")
        .await
        .expect("测试：第一次注册");
    let first_short_id = fake_first
        .short_id_of(&peer_secret)
        .expect("测试：第一个短 ID");
    let fake_again = FakeDirectory::new();
    let filler = SecretKey::generate();
    fake_again
        .register(&filler, "别家设备", "windows", "")
        .await
        .expect("测试：占位注册");
    fake_again
        .register(&peer_secret, "老朋友", "windows", "")
        .await
        .expect("测试：重注册");
    let second_short_id = fake_again.short_id_of(&peer_secret).expect("测试：新短 ID");
    assert_ne!(
        first_short_id, second_short_id,
        "重注册必须换短 ID，否则这个测试什么都没钉"
    );

    // 信任经 trust_current 落盘：键是节点 id 的 JSON 串。
    settings_ui::trust_current(dir.path(), &peer_id, permission::CONTROL, "老朋友")
        .expect("测试：写信任名单");
    let trusted = Arc::new(TrustedDevices::open(dir.path()).expect("测试：可信名单"));
    let list = trusted.list().expect("测试：读名单");
    assert_eq!(list.len(), 1, "信任必须进名单");
    let key_json = serde_json::to_string(&peer_id).expect("测试：序列化节点 id");
    assert_eq!(list[0].0, key_json, "名单的键必须是节点公钥的 JSON 串");
    assert!(
        !list[0].0.contains(&first_short_id) && !list[0].0.contains(&second_short_id),
        "名单的键不得引用任何短 ID"
    );

    // 换了短 ID 的同一节点，经目录路径（无票据、无码）来：免提示放行。
    // 拨号端就用这个节点密钥（它的端点 id = peer_id，名单记的正是它）。
    let grace = Arc::new(GraceTrust::new());
    let security = settings_ui::SecuritySettings {
        code: false,
        prompt: true,
        dual: false,
        refresh: CodeRefresh::AfterSession,
    };
    let trust_flag = Arc::new(AtomicBool::new(false));
    let caps = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };
    let prompts = Arc::new(AtomicUsize::new(0));
    {
        let (controlled, _unused_peer) = f1_ends().await;
        let peer = build_endpoint(&EndpointConfig {
            bind: Some("127.0.0.1:0".parse().expect("测试：解析回环地址")),
            secret_key: Some(peer_secret.clone()),
            ..Default::default()
        })
        .await
        .expect("测试：绑定主控端（用受信的节点密钥）");
        let prompts_round = Arc::clone(&prompts);
        let hooks = controlled::build_security_hooks(
            &security,
            auth_ui::trusted_closure(Arc::clone(&trusted), Arc::clone(&grace)),
            None,
            dir.path().to_path_buf(),
            Arc::clone(&trust_flag),
            move |_request: ConnectRequest| {
                prompts_round.fetch_add(1, Ordering::Relaxed);
                Box::pin(async { Decision::Reject(RejectReason::Unauthorized) })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
            },
        );
        let tokens = TicketTokens::default();
        let accept = {
            let controlled = controlled.clone();
            tokio::spawn(async move {
                accept_controller_auth_within(
                    &controlled,
                    f1_offer(),
                    false,
                    tokens,
                    hooks,
                    LADDER_BOUND,
                    LADDER_BOUND,
                    our_features(),
                )
                .await
            })
        };
        let session = timeout(
            DIAL_BOUND,
            connect_controller_addr(
                &peer,
                &controlled.addr,
                caps.clone(),
                permission::CONTROL,
                None,
                None,
                || {},
                our_features(),
            ),
        )
        .await
        .expect("拨号没有在界内完成")
        .expect("测试：名单里的对端必须免提示放行");
        assert_eq!(session.permission(), permission::CONTROL);
        let outcome = accept
            .await
            .expect("测试：接受任务 panic 了")
            .expect("测试：接受回合失败");
        assert!(matches!(outcome, AcceptOutcome::Session(_)));
        assert_eq!(
            prompts.load(Ordering::Relaxed),
            0,
            "名单按节点公钥记：换了短 ID 的同一节点不得弹窗"
        );
    }
    // 对照组：陌生的节点走同一条路要弹窗（拒绝收场也算弹过）。
    {
        let (controlled, peer) = f1_ends().await;
        let prompts_round = Arc::clone(&prompts);
        let hooks = controlled::build_security_hooks(
            &security,
            auth_ui::trusted_closure(Arc::clone(&trusted), Arc::clone(&grace)),
            None,
            dir.path().to_path_buf(),
            Arc::clone(&trust_flag),
            move |_request: ConnectRequest| {
                prompts_round.fetch_add(1, Ordering::Relaxed);
                Box::pin(async { Decision::Reject(RejectReason::Unauthorized) })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
            },
        );
        let tokens = TicketTokens::default();
        let accept = {
            let controlled = controlled.clone();
            tokio::spawn(async move {
                accept_controller_auth_within(
                    &controlled,
                    f1_offer(),
                    false,
                    tokens,
                    hooks,
                    LADDER_BOUND,
                    LADDER_BOUND,
                    our_features(),
                )
                .await
            })
        };
        let dial = timeout(
            DIAL_BOUND,
            connect_controller_addr(
                &peer,
                &controlled.addr,
                caps.clone(),
                permission::CONTROL,
                None,
                None,
                || {},
                our_features(),
            ),
        )
        .await
        .expect("拨号没有在界内完成");
        assert!(
            matches!(
                dial,
                Err(ConnectError::Rejected(RejectReason::Unauthorized))
            ),
            "陌生节点的提示拒绝必须按拒绝收场，实际 {dial:?}"
        );
        let _ = accept.await.expect("测试：接受任务 panic 了");
        assert_eq!(
            prompts.load(Ordering::Relaxed),
            1,
            "不在名单的节点必须弹窗（提示档）"
        );
    }
}

/// 访问密码只以 Argon2id 记录落盘：password.json 的字节不含明文；换新策略
/// 原样保留；清除后记录没了、策略还在。
#[test]
fn a_fixed_password_is_stored_only_as_a_record() {
    let dir = tempdir().expect("测试：临时目录");
    // 先存一个换新策略：set_fixed_password 必须原样保留它。
    PasswordStoreFile::open(dir.path())
        .expect("测试：打开 password 存储")
        .save(&PasswordFile {
            fixed: None,
            refresh: Some(CodeRefresh::Never),
        })
        .expect("测试：保存换新策略");

    settings_ui::set_fixed_password(dir.path(), FIXED_CODE).expect("测试：设置访问密码");

    // password.json 的字节不含明文。
    let bytes = std::fs::read(dir.path().join("password.json")).expect("测试：读 password.json");
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        !text.contains(FIXED_CODE),
        "访问密码的明文落进了 password.json"
    );
    // 记录在，且确实验得住那个密码（本地的自检，核心的 verify）。
    let stored = PasswordStoreFile::open(dir.path())
        .expect("测试：重开 password 存储")
        .load()
        .expect("测试：读回 password.json");
    let record = stored.fixed.expect("访问密码记录必须落盘");
    assert!(record.verify(FIXED_CODE), "落盘的记录验不住原密码");
    assert_eq!(
        stored.refresh,
        Some(CodeRefresh::Never),
        "换新策略被 set_fixed_password 动了"
    );

    // 清除：记录没了，策略还在。
    settings_ui::clear_fixed_password(dir.path()).expect("测试：清除访问密码");
    let cleared = PasswordStoreFile::open(dir.path())
        .expect("测试：重开 password 存储")
        .load()
        .expect("测试：读回 password.json");
    assert!(cleared.fixed.is_none(), "清除后记录必须没了");
    assert_eq!(cleared.refresh, Some(CodeRefresh::Never));
}

/// 11 个字符的固定密码被核心拒绝（R-2A-6），界面把它翻成那行说明文案；
/// 拒绝时盘上不留任何记录。
#[test]
fn a_short_fixed_password_is_refused_with_the_explainer() {
    let dir = tempdir().expect("测试：临时目录");
    let short = "abcdefghijk"; // 恰好 11 个字符
    assert_eq!(short.chars().count(), 11);

    let error = settings_ui::set_fixed_password(dir.path(), short).expect_err("11 个字符必须被拒");
    assert!(
        matches!(
            error,
            yq_app_desktop::AppError::Password(yq_core::auth::AuthError::TooShort)
        ),
        "必须是核心的 TooShort，实际 {error:?}"
    );
    // 界面的翻译：那行说明文案常量，一字不差。
    assert_eq!(
        settings_ui::password_error_hint(&error),
        Some(settings_ui::PASSWORD_TOO_SHORT_HINT),
        "TooShort 必须翻成界面的一行说明"
    );
    assert_eq!(
        settings_ui::PASSWORD_TOO_SHORT_HINT,
        "至少 12 个字符：短密码会在冒充的机器上被离线猜出来"
    );
    // 拒绝时盘上什么都不留。
    let stored = PasswordStoreFile::open(dir.path())
        .expect("测试：打开 password 存储")
        .load()
        .expect("测试：读回 password.json");
    assert!(stored.fixed.is_none(), "被拒的密码不得留下记录");
}

/// 一键生成的访问密码：16 个字符、只含 31 字符无易混字符表、
/// `PasswordRecord::new_fixed` 接受（达到 R-2A-6 的门槛）。
#[test]
fn the_generated_password_is_sixteen_strong_characters() {
    let generated = settings_ui::generate_fixed_password().expect("测试：生成访问密码");
    assert_eq!(
        generated.chars().count(),
        16,
        "一键生成的访问密码必须 16 个字符"
    );
    let alphabet: Vec<char> = auth_ui::CODE_ALPHABET.iter().map(|&b| b as char).collect();
    assert!(
        generated.chars().all(|ch| alphabet.contains(&ch)),
        "生成的密码只能含 31 字符无易混字符表"
    );
    assert!(
        PasswordRecord::new_fixed(&generated).is_ok(),
        "生成的密码必须达到固定密码的长度门槛"
    );
}

// ===========================================================================
// 访问密码的「修改」不在界面线程上派生（Task 11 评审 S-T11-1）。窗口装配
// 走 `security_ui::register_settings_callbacks`（评审 R-T11-1 搬出来的那一
// 段），平台用 `common/snapshots.rs` 的无头软件平台（与 ui_snapshots 同一
// 个专用界面线程；本测试是该二进制里唯一用它的）。
// ===========================================================================

// 本二进制只用 `on_ui_thread`（界面线程 + 无头软件平台）；渲染与像素的
// 帮手归 ui_snapshots，在这里没用到，压掉 dead_code。
#[allow(dead_code)]
#[path = "common/snapshots.rs"]
mod snapshots;

use yq_app_desktop::security_ui;
use yq_app_desktop::ui::MainWindowHandle;

/// 「修改」一点，回调就返回：Argon2id 的派生不在回调里同步跑（跑完状态
/// 行才会回投），点按钮不冻住窗口。派生本身照样发生：有界等待记录落盘。
#[test]
fn the_password_change_returns_without_deriving() {
    let dir = tempdir().unwrap();
    let dir_path = dir.path().to_path_buf();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = runtime.handle().clone();
    snapshots::on_ui_thread(move || {
        // 数据目录指到临时目录：这个测试不许碰用户的 %LOCALAPPDATA%（环境
        // 变量在记录落盘之后才撤，见下面的等待循环之后）。本二进制的其他
        // 测试不读这个变量，set_var 的并发顾虑不适用。
        // SAFETY: edition 2024 把进程环境的修改标成 unsafe；这里没有别的
        // 线程在读它（见上）。
        unsafe { std::env::set_var("YQDESK_DATA_DIR", &dir_path) };
        let window = MainWindowHandle::new().unwrap();
        let ui = window.component().upgrade().unwrap();
        let candidate = "a-long-enough-passphrase";
        ui.set_new_password(candidate.into());
        ui.set_new_password_again(candidate.into());
        security_ui::register_settings_callbacks(&window, &handle);
        ui.invoke_change_password();
        // 回调一返回就读状态行：派生不在回调里时它还是空的（结果要等阻塞
        // 任务完成才回投）；派生若还在回调里同步跑，读到的已经是
        // 「访问密码已更新」——这就是这条测试要钉住的旧形状。
        assert_eq!(
            ui.get_password_status(),
            "",
            "「修改」回调返回时状态行已被写：派生还在界面线程上同步跑"
        );
    });
    // 派生确实发生了（只是不在界面线程上）：有界等待访问密码的记录落盘
    // （ARGON_BOUND 防挂起，不当速度断言）。记录存在即阻塞任务已经调过
    // data_dir()——此刻撤掉环境变量是安全的。
    let deadline = std::time::Instant::now() + ARGON_BOUND;
    let store = PasswordStoreFile::open(dir.path()).unwrap();
    while store.load().unwrap().fixed.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "访问密码的记录没有在 {ARGON_BOUND:?} 内落盘：派生没有发生"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: 同上，本二进制没有别的读者。
    unsafe { std::env::remove_var("YQDESK_DATA_DIR") };
    runtime.shutdown_timeout(Duration::from_secs(5));
}

/// 中继限码是纯函数（Task 13）：走中继的会话起步码率钳到
/// [`yq_app_desktop::supervise::RELAY_BITRATE_CAP_KBPS`]（20 000 kbps，裁决
/// R-2A-5），直连原样，低于上限不放大。会话建立时钳一次；路径升级回直连
/// 不回补（计划 3 的自适应管动态）。Debug 构建即跑，无性能界限。
#[test]
fn a_relay_session_is_rate_capped_in_the_config() {
    use yq_app_desktop::supervise::{RELAY_BITRATE_CAP_KBPS, capped_bitrate_kbps};
    use yq_core::transport::PathKind;

    assert_eq!(
        capped_bitrate_kbps(80_000, PathKind::Relay),
        RELAY_BITRATE_CAP_KBPS,
        "走中继的请求码率必须钳到上限"
    );
    assert_eq!(
        capped_bitrate_kbps(80_000, PathKind::Relay),
        20_000,
        "上限是 20 000 kbps"
    );
    assert_eq!(
        capped_bitrate_kbps(8_000, PathKind::Direct),
        8_000,
        "直连的码率原样"
    );
    assert_eq!(
        capped_bitrate_kbps(15_000, PathKind::Relay),
        15_000,
        "低于上限的请求不放大"
    );
}
