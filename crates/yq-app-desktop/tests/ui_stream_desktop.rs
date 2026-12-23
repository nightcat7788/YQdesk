//! 串流窗口胶水的桌面测试。winit 后端的窗口只由事件循环里的
//! `ensure_window(&ActiveEventLoop)` 创建：测试必须真的跑事件循环（与
//! `ui_handles_cross_thread`、`first_text` 同一仓库写法——看门狗限时退出，
//! 断言在循环内置位、循环后检查），在测试线程上空转
//! `update_timers_and_animations()` 永远等不到 winit 窗口。
//! 需要桌面会话和显卡，默认忽略：
//! `cargo test -p yq-app-desktop --test ui_stream_desktop -- --ignored --nocapture --test-threads=1`。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::ComponentHandle as _;
use yq_app_desktop::stream_input::{Capture, InputSink, attach, filter_installed};
use yq_app_desktop::ui::StreamWindow;
use yq_core::protocol::InputEvent;

/// The capture needs a sink; this test does not look at what it sends.
struct Sink;

impl InputSink for Sink {
    fn send(&self, _event: InputEvent) {}
}

#[test]
#[ignore = "需要桌面会话和显卡（会弹出真实窗口）"]
fn the_glue_attaches_to_a_real_window_and_the_filter_goes_on_it() {
    let ui = StreamWindow::new().unwrap();
    ui.show().unwrap();
    attach(&ui, Rc::new(RefCell::new(Capture::new(Arc::new(Sink)))));
    // 看门狗：10 秒后强制退出事件循环，让“过滤器没装上”表现为断言失败而
    // 不是测试挂死（与 ui_handles_cross_thread 同一写法）。
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(10));
        let _ = slint::quit_event_loop();
    });
    // 测试线程在事件循环里，看不见装没装：循环内的定时器每 100 ms 问一次
    // 过滤器，装上了就置位并退出循环。过滤器装上意味着三件事都在活窗口上
    // 发生过：winit 的窗口真的存在（with_winit_window 把它交了出来）、
    // `set_ime_allowed` 已调、`InjectedInputFilter::install` 已装到这个
    // 窗口的 HWND 上——install_filter_when_ready 的定时器也在这个循环里跑。
    let installed = Arc::new(AtomicBool::new(false));
    let check = Rc::new(slint::Timer::default());
    {
        let installed = Arc::clone(&installed);
        check.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(100),
            move || {
                if filter_installed() {
                    installed.store(true, Ordering::SeqCst);
                    let _ = slint::quit_event_loop();
                }
            },
        );
    }
    slint::run_event_loop_until_quit().unwrap();
    drop(check);
    assert!(
        installed.load(Ordering::SeqCst),
        "过滤器没有装上：事件循环是被看门狗结束的"
    );
    let _ = ui.hide();
}
