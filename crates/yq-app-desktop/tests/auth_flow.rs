//! 授权装配的无头测试（计划 Task 9）：只测 `auth_ui` 的装配逻辑，不开窗
//! （窗口断言归外壳的 `ui_snapshots`）。纪律：临时验证码的明文是本机运行
//! 秘密——不打印、不进断言消息；两份 `PasswordRecord` 不用 `==` 比较
//! （评审规则：derive 的比较非常数时间），改比公开的盐；数据目录全用
//! 临时目录，不碰用户真实数据；不碰网络。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::PoisonError;
use std::time::Duration;

use iroh::SecretKey;
use tempfile::tempdir;
use tokio::time::timeout;

use yq_app_desktop::auth_ui;
use yq_core::auth::{GraceTrust, PasswordRecord, RateLimiterState, compute_proof, proof_key};
use yq_core::protocol::permission;
use yq_core::settings::{
    AuthStateFile, CodeRefresh, PasswordFile, PasswordStoreFile, TrustedDevices,
};
use yq_core::transport::controlled::PasswordAttemptError;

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
