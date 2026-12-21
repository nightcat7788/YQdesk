//! 应用数据目录：`%LOCALAPPDATA%\YQdesk`，不存在就建。测试可用
//! `YQDESK_DATA_DIR` 环境变量把它指到别处（通常是临时目录），不碰用户
//! 真实的数据。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// 返回应用数据目录，不存在就创建：设了 `YQDESK_DATA_DIR` 就是它（不再
/// 套一层 `YQdesk`），否则是 `%LOCALAPPDATA%\YQdesk`。
pub fn data_dir() -> Result<PathBuf, std::io::Error> {
    let dir = data_dir_from(
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        std::env::var_os("YQDESK_DATA_DIR"),
    )
    .ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "%LOCALAPPDATA% 未设置，无法定位 YQdesk 数据目录",
        )
    })?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 纯函数，只算路径，不碰文件系统：有 `override_dir`（`YQDESK_DATA_DIR`）
/// 就是它；否则是 `base` 下的 `YQdesk`；两者都没有是 `None`。
pub fn data_dir_from(base: Option<PathBuf>, override_dir: Option<OsString>) -> Option<PathBuf> {
    match override_dir {
        Some(dir) => Some(PathBuf::from(dir)),
        None => base.map(|base| base.join("YQdesk")),
    }
}

/// 在给定目录下拼出 `YQdesk` 数据目录并创建（幂等）。
pub fn data_dir_under(base: &Path) -> Result<PathBuf, std::io::Error> {
    let dir = base.join("YQdesk");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
