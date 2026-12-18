//! Scene window smoke test. Needs an interactive desktop session to create
//! a real top-level window, so it is ignored by default.

use yq_bench::scene::SceneWindow;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn scene_window_creates_ticks_and_pumps_with_the_expected_title() {
    let mut window = SceneWindow::new(320, 240).expect("SceneWindow::new(320, 240)");
    window.tick(1);
    assert!(
        window.pump_events(),
        "pump_events should stay true while the window is open"
    );

    let mut buf = [0u16; 32];
    let len =
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(window.hwnd, &mut buf) };
    let title = String::from_utf16_lossy(&buf[..len as usize]);
    assert_eq!(title, "YQbench scene");
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn scene_window_can_be_created_again_after_drop() {
    // 第一个场景窗口完整走一遍建、画、抽消息的生命周期后关闭。
    {
        let mut window = SceneWindow::new(320, 240).expect("first SceneWindow::new");
        window.tick(1);
        assert!(
            window.pump_events(),
            "pump_events should stay true while the first window is open"
        );
    }
    // 再建第二个：窗口类必须仍在（按进程注册、不随实例注销）。
    let mut second = SceneWindow::new(320, 240).expect("second SceneWindow::new after drop");
    second.tick(1);
    assert!(
        second.pump_events(),
        "pump_events should stay true while the second window is open"
    );
}
