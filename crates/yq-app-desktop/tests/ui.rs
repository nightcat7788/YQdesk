//! UI 句柄：需要桌面会话和显卡，因此在锁定的桌面上跳过（`--ignored` 才会运行）。

use yq_app_desktop::ui::{MainWindowHandle, StreamWindowHandle};

fn assert_send<T: Send>(_: &T) {}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn main_window_handle_creates_and_setters_do_not_panic() {
    let handle = MainWindowHandle::new().unwrap();
    handle.set_ticket("TICKET test-ticket".into());
    handle.set_status("等待主控端连接".into());
    handle.set_detail("".into());
    handle.show().unwrap();
}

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

#[test]
#[ignore = "需要桌面会话和显卡"]
fn handles_are_send_and_updatable_from_another_thread() {
    let main = MainWindowHandle::new().unwrap();
    let stream = StreamWindowHandle::new().unwrap();
    assert_send(&main);
    assert_send(&stream);

    std::thread::scope(|scope| {
        scope.spawn(|| main.set_status("来自工作线程".into()));
        scope.spawn(|| stream.set_status("来自工作线程".into()));
    });
}
