mod common;
use std::sync::Mutex;

use yq_core::transport::keys::{KeyStoreError, SecretStore, load_or_create};
use yq_core::transport::{EndpointConfig, build_endpoint};

/// 一个可以被测试摆布的存储：`stored` 是它"磁盘上"的 32 字节，`fail_load`
/// 让 `load` 报错，`fail_discard`、`fail_save` 同理；`discarded` 记 `discard`
/// 被调过没有。
struct FakeStore {
    stored: Mutex<Option<[u8; 32]>>,
    fail_load: bool,
    fail_discard: bool,
    fail_save: bool,
    discarded: Mutex<bool>,
}

impl FakeStore {
    fn empty() -> Self {
        Self {
            stored: Mutex::new(None),
            fail_load: false,
            fail_discard: false,
            fail_save: false,
            discarded: Mutex::new(false),
        }
    }
}

impl SecretStore for FakeStore {
    fn load(&self) -> Result<Option<iroh::SecretKey>, KeyStoreError> {
        if self.fail_load {
            return Err(KeyStoreError("unreadable".into()));
        }
        Ok(self
            .stored
            .lock()
            .unwrap()
            .map(|bytes| iroh::SecretKey::from_bytes(&bytes)))
    }

    fn discard(&self) -> Result<(), KeyStoreError> {
        *self.discarded.lock().unwrap() = true;
        if self.fail_discard {
            return Err(KeyStoreError("cannot move the file".into()));
        }
        *self.stored.lock().unwrap() = None;
        Ok(())
    }

    fn save(&self, key: &iroh::SecretKey) -> Result<(), KeyStoreError> {
        if self.fail_save {
            return Err(KeyStoreError("disk full".into()));
        }
        *self.stored.lock().unwrap() = Some(key.to_bytes());
        Ok(())
    }
}

#[test]
fn the_first_run_creates_a_key_and_later_runs_keep_it() {
    let store = FakeStore::empty();
    let first = load_or_create(&store).unwrap();
    assert!(!first.replaced_unreadable);
    assert!(
        store.stored.lock().unwrap().is_some(),
        "the new key was not saved"
    );
    let again = load_or_create(&store).unwrap();
    assert_eq!(again.key.public(), first.key.public());
    assert!(!again.replaced_unreadable);
}

#[test]
fn an_unreadable_key_is_moved_aside_and_replaced() {
    let store = FakeStore {
        fail_load: true,
        ..FakeStore::empty()
    };
    let replaced = load_or_create(&store).unwrap();
    assert!(
        replaced.replaced_unreadable,
        "the caller must be told the identity changed"
    );
    assert!(
        *store.discarded.lock().unwrap(),
        "the unreadable key was not moved aside"
    );
    assert!(
        store.stored.lock().unwrap().is_some(),
        "the new key was not saved"
    );
}

#[test]
fn nothing_is_overwritten_when_the_unreadable_key_cannot_be_moved() {
    let store = FakeStore {
        fail_load: true,
        fail_discard: true,
        ..FakeStore::empty()
    };
    let err = load_or_create(&store).unwrap_err();
    assert!(err.to_string().contains("cannot move the file"));
    assert!(
        store.stored.lock().unwrap().is_none(),
        "a new key was saved over the unreadable one"
    );
}

#[test]
fn a_failed_save_is_reported() {
    let store = FakeStore {
        fail_save: true,
        ..FakeStore::empty()
    };
    let err = load_or_create(&store).unwrap_err();
    assert!(err.to_string().contains("disk full"));
}

#[tokio::test]
async fn an_endpoint_built_with_a_stored_key_keeps_its_node_id() {
    let key = iroh::SecretKey::generate();
    let first = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        secret_key: Some(key.clone()),
        ..Default::default()
    })
    .await
    .unwrap();
    let id = first.addr.id;
    first.endpoint.close().await;
    let second = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        secret_key: Some(key),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(second.addr.id, id);
    // 不给密钥：照旧每次一把新钥匙。
    let other = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_ne!(other.addr.id, id);
}
