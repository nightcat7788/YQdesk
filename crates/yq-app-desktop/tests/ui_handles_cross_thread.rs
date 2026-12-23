//! 跨线程 UI 更新的桌面测试。Slint 平台是进程全局且线程亲和的——同一个
//! 二进制里的第二个测试会得到 “The Slint platform was initialized in
//! another thread”（缺陷 4 的原始形态：三个测试挤在一个 `ui.rs` 里，
//! 先跑的那个在自己线程上选走了平台）。所以每个需要界面的测试单独一个
//! 文件（一个二进制一个平台），见仓库决定（fix F8）。
//! 需要桌面会话和显卡，默认忽略：
//! `cargo test -p yq-app-desktop --test ui_handles_cross_thread -- --ignored --nocapture --test-threads=1`。

use yq_app_desktop::ui::{MainWindowHandle, StreamWindowHandle};

fn assert_send<T: Send>(_: &T) {}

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

    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        let _ = slint::quit_event_loop();
    });

    let stream_weak = stream.component();
    std::thread::scope(|scope| {
        let verified = verified.clone();
        scope.spawn(move || {
            stream.set_status("来自工作线程".into());
            stream_weak
                .upgrade_in_event_loop(move |window| {
                    assert_eq!(window.get_status(), "来自工作线程");
                    verified.store(true, Ordering::SeqCst);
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
