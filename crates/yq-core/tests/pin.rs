use iroh::SecretKey;
use yq_core::pin::*;

#[test]
fn new_known_and_changed() {
    let dir = tempfile::tempdir().unwrap();
    let store = PinStore::open(dir.path()).unwrap();
    let id = SecretKey::generate().public();
    assert_eq!(store.check("pc", &id).unwrap(), PinCheck::New);
    store.remember("pc", &id).unwrap();
    assert_eq!(store.check("pc", &id).unwrap(), PinCheck::Known);
    assert_eq!(
        store.check("pc", &SecretKey::generate().public()).unwrap(),
        PinCheck::Changed
    );
    // 重新打开后记录还在
    let store = PinStore::open(dir.path()).unwrap();
    assert_eq!(store.check("pc", &id).unwrap(), PinCheck::Known);
}

#[test]
fn corrupt_file_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pinned_nodes.json"), b"not json").unwrap();
    assert!(matches!(
        PinStore::open(dir.path()),
        Err(PinError::Corrupt(_))
    ));
}
