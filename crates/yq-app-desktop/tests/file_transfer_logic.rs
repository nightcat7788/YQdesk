//! 文件传输的应用侧逻辑（无窗口）：接收目录与被控端装配。测试只碰自己的
//! 临时目录；纯函数的用例不碰环境变量（与 `paths.rs` 同一形状）。

#[test]
fn the_receive_dir_follows_the_override() {
    // 纯函数（不碰环境变量）：override 在 → 就是它；否则 home\Downloads\YQdesk；
    // 两个都没有 → None。与 paths::data_dir_from 的测试同一形状。
    use std::path::PathBuf;
    let home = PathBuf::from("C:/Users/someone");
    // 没设环境变量：home 下的 Downloads\YQdesk
    assert_eq!(
        yq_app_desktop::file_transfer::receive_dir_from(Some(home.clone()), None),
        Some(home.join("Downloads").join("YQdesk"))
    );
    // 设了 YQDESK_DOWNLOAD_DIR：就是它，不再套 Downloads\YQdesk，也不要求 home 存在
    let pointed = PathBuf::from("D:/scratch/yq-downloads");
    assert_eq!(
        yq_app_desktop::file_transfer::receive_dir_from(
            None,
            Some(pointed.clone().into_os_string())
        ),
        Some(pointed)
    );
    // 两者都没有：没有目录可用
    assert_eq!(
        yq_app_desktop::file_transfer::receive_dir_from(None, None),
        None
    );
}
