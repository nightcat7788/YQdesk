//! 主窗口句柄的桌面测试。Slint 平台是进程全局且线程亲和的：一个测试二进制
//! 只起一个平台（见 `ui_handles_cross_thread.rs` 的注释），所以每个需要
//! 界面的测试单独一个文件。需要桌面会话和显卡，默认忽略：
//! `cargo test -p yq-app-desktop --test ui_main_window -- --ignored --nocapture`。

use yq_app_desktop::ui::MainWindowHandle;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn main_window_handle_creates_and_setters_do_not_panic() {
    let handle = MainWindowHandle::new().unwrap();
    handle.set_ticket("TICKET test-ticket".into());
    handle.set_status("等待主控端连接".into());
    handle.set_detail("".into());
    handle.show().unwrap();
}
