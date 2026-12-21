//! 第一次画文字的计时实验（桌面测试，默认不跑）：
//! `YQ_TEXT_TIMING=1 cargo test -p yq-app-desktop -j 6 --test first_text -- --ignored --nocapture`
//! 先显示一个没有文字的串流窗口，再显示一个带中文的：第一次渲染付的是管线、着色器和第一次
//! 呈现，第二次多付的才是文字。逐项的时长由打补丁的渲染器打到标准错误上。

use std::time::Duration;

use yq_app_desktop::ui::StreamWindowHandle;

#[test]
#[ignore = "需要桌面会话和显卡（会弹出真实窗口）"]
fn the_first_text_render_is_split_into_fonts_and_the_rest() {
    let plain = StreamWindowHandle::new().unwrap();
    plain.set_status(String::new());
    plain.set_physical_size(640, 360);
    plain.show().unwrap();
    let text = StreamWindowHandle::new().unwrap();
    text.set_status("连接中… 被控端的公钥：a1b2c3d4e5f6".into());
    text.set_physical_size(640, 360);
    text.show().unwrap();
    // 看门狗：6 秒后退出事件循环（与 `ui_handles_cross_thread` 同一写法）。
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(6));
        let _ = slint::quit_event_loop();
    });
    let _ = slint::run_event_loop();
}
