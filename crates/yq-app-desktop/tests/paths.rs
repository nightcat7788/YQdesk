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

#[test]
fn the_data_dir_can_be_pointed_elsewhere() {
    use std::path::PathBuf;
    let base = PathBuf::from("C:/Users/someone/AppData/Local");
    // 没设环境变量：%LOCALAPPDATA%\YQdesk
    assert_eq!(
        yq_app_desktop::paths::data_dir_from(Some(base.clone()), None),
        Some(base.join("YQdesk"))
    );
    // 设了 YQDESK_DATA_DIR：就是它，不再套一层 YQdesk，也不要求 %LOCALAPPDATA% 存在
    let pointed = PathBuf::from("D:/scratch/yq-test");
    assert_eq!(
        yq_app_desktop::paths::data_dir_from(None, Some(pointed.clone().into_os_string())),
        Some(pointed)
    );
    // 两者都没有：没有目录可用
    assert_eq!(yq_app_desktop::paths::data_dir_from(None, None), None);
}
