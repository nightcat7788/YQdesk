//! 数据目录：在临时目录下测 `data_dir_under`，不要碰用户的 `%LOCALAPPDATA%`。

#[test]
fn data_dir_under_creates_yqdesk_and_is_idempotent() {
    let base = tempfile::tempdir().unwrap();
    let first = yq_app_desktop::paths::data_dir_under(base.path()).unwrap();
    assert_eq!(first, base.path().join("YQdesk"));
    assert!(first.is_dir(), "first call must create the directory");

    let second = yq_app_desktop::paths::data_dir_under(base.path()).unwrap();
    assert_eq!(second, first);
    assert!(
        second.is_dir(),
        "second call must leave the directory in place"
    );
}
