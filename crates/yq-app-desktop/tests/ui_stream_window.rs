//! 串流窗口句柄的桌面测试。Slint 平台是进程全局且线程亲和的：一个测试二进制
//! 只起一个平台（见 `ui_handles_cross_thread.rs` 的注释），所以每个需要
//! 界面的测试单独一个文件。需要桌面会话和显卡，默认忽略：
//! `cargo test -p yq-app-desktop --test ui_stream_window -- --ignored --nocapture`。

use yq_app_desktop::ui::StreamWindowHandle;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn stream_window_handle_creates_and_setters_do_not_panic() {
    let handle = StreamWindowHandle::new().unwrap();
    handle.set_stats("0 fps  0 kbps".into());
    handle.set_status("连接中…".into());
    handle.set_physical_size(1280, 720);
    let _component = handle.component();
    handle.show().unwrap();
}
