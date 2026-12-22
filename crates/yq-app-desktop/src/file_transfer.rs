//! 文件传输的应用侧入口。接收目录的两个函数先落（被控端装配要用；Task 10
//! 再把窗口、三个入口与拖放接进来）。

use std::ffi::OsString;
use std::path::PathBuf;

/// 纯函数，只算路径，不碰文件系统（测试不碰环境变量，模式同
/// [`crate::paths::data_dir_from`]）：有 `override_dir`
/// （`YQDESK_DOWNLOAD_DIR`）就是它；否则是 `home` 下的 `Downloads\YQdesk`；
/// 两者皆缺是 `None`。
pub fn receive_dir_from(home: Option<PathBuf>, override_dir: Option<OsString>) -> Option<PathBuf> {
    match override_dir {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home.map(|home| home.join("Downloads").join("YQdesk")),
    }
}

/// 读 `%USERPROFILE%` 与 `YQDESK_DOWNLOAD_DIR` 再调 [`receive_dir_from`]；
/// 目录不存在就建（幂等）。
pub fn receive_dir() -> std::io::Result<PathBuf> {
    let dir = receive_dir_from(
        std::env::var_os("USERPROFILE").map(PathBuf::from),
        std::env::var_os("YQDESK_DOWNLOAD_DIR"),
    )
    .ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "%USERPROFILE% 未设置，无法定位文件接收目录",
        )
    })?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
