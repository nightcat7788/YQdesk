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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    let main = MainWindowHandle::new().unwrap();
    let stream = StreamWindowHandle::new().unwrap();
    assert_send(&main);
    assert_send(&stream);

    // 直接调用路径（本测试线程就是界面线程）：属性立即生效并可读回。
    stream.set_status("来自界面线程".into());
    assert_eq!(
        stream.component().upgrade().unwrap().get_status(),
        "来自界面线程"
    );
    main.set_status("来自界面线程".into());

    // 工作线程先排更新、紧接着排在界面线程上校验属性的闭包：事件循环按入
    // 队顺序处理，所以校验运行时更新一定已经生效。verified 只在校验闭包里
    // 置位；看门狗 10 秒后强制退出事件循环，让“更新丢了”表现为断言失败
    // 而不是测试挂死。
    let verified = Arc::new(AtomicBool::new(false));
    let quit = Arc::new(AtomicBool::new(false));

    let watchdog_quit = quit.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        watchdog_quit.store(true, Ordering::SeqCst);
        let _ = slint::quit_event_loop();
    });

    let stream_weak = stream.component();
    std::thread::scope(|scope| {
        let verified = verified.clone();
        let quit = quit.clone();
        scope.spawn(move || {
            stream.set_status("来自工作线程".into());
            stream_weak
                .upgrade_in_event_loop(move |window| {
                    assert_eq!(window.get_status(), "来自工作线程");
                    verified.store(true, Ordering::SeqCst);
                    quit.store(true, Ordering::SeqCst);
                    let _ = slint::quit_event_loop();
                })
                .expect("事件循环代理随组件一起创建");
        });
        // MainWindowHandle 走的是同一段 dispatch 代码；从工作线程更新不 panic。
        scope.spawn(|| main.set_status("来自工作线程".into()));
    });

    slint::run_event_loop_until_quit().unwrap();

    assert!(
        verified.load(Ordering::SeqCst),
        "跨线程更新没有送达：事件循环是被看门狗结束的"
    );
}
