//! 应用数据目录：`%LOCALAPPDATA%\YQdesk`，不存在就建。

use std::path::{Path, PathBuf};

/// 返回应用数据目录 `%LOCALAPPDATA%\YQdesk`，不存在就创建。
pub fn data_dir() -> Result<PathBuf, std::io::Error> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "%LOCALAPPDATA% 未设置，无法定位 YQdesk 数据目录",
        )
    })?;
    data_dir_under(Path::new(&base))
}

/// 在给定目录下拼出 `YQdesk` 数据目录并创建（幂等）。
pub fn data_dir_under(base: &Path) -> Result<PathBuf, std::io::Error> {
    let dir = base.join("YQdesk");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
