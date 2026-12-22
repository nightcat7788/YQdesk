//! 文件传输窗口（Task 9）的无头截图与像素断言：`MinimalSoftwareWindow` +
//! 软件渲染（脚手架与 `ui_snapshots` 共用 `common/snapshots.rs`，同一个
//! 纪律——平台线程亲和，全部断言在一个专用界面线程上排队跑，桌面不出窗）。
//!
//! 四条断言盯住参考稿 §5 的关键视觉：
//! 1. 「传输中」行画出进度条：状态列里出现主色蓝的填充；
//! 2. 「✓ 已发送」用主色蓝（§7）、「✓ 已接收」用在线绿；
//! 3. 「失败」行用危险红（状态六种里的最后一种）；
//! 4. 两个发送按钮由 `sending-possible`/`pulling-possible` 独立驱动：
//!    可用时主色蓝，`sending-possible` 翻假后只有「发送 →」变禁用灰
//!    （`Theme.primary-disabled-bg`），「← 发送」仍是主色。
//!
//! PNG 写到环境变量 `YQ_UI_SNAPSHOT_DIR` 指定的目录（未设置则只断言）。
//! 样例数据全是假的：路径是演示用的占位，不指向本机真实目录。
//!
//! 断言区域的坐标来自 file_window.slint 里写死的版式（两边注释互为镜像）：
//! 窗口 1000×700，根布局内边距 12、行距 10；标题行 32、浏览器区 340，
//! 传输卡从 y=404 起；卡内边距上 8、左右 10；卡内标题行 40、表头 24、
//! 行高 40，传输行从 y=488 起每行 40；传输表列宽 名称 150、状态 120
//! （状态列 x=178..298）；发送按钮的中列 x=440..560。

#[path = "common/snapshots.rs"]
mod snapshots;

use std::rc::Rc;

use slint::{ComponentHandle as _, platform::software_renderer::MinimalSoftwareWindow};

use yq_app_desktop::ui::{BrowserEntry, FileWindowHandle, TransferRow};

use snapshots::{
    HEIGHT, WIDTH, buffers_equal, count_color, count_color_in, last_window, on_ui_thread, render,
    save_png, snapshot_dir,
};

/// 主题里的颜色（theme.slint 的同组值，断言直接引用）：
/// 主色蓝、在线绿、危险红、主按钮禁用底、窗口底色。
const PRIMARY: (u8, u8, u8) = (0x33, 0x70, 0xFF);
const ONLINE: (u8, u8, u8) = (0x34, 0xC7, 0x24);
const DANGER: (u8, u8, u8) = (0xF5, 0x4A, 0x45);
const DISABLED_BG: (u8, u8, u8) = (0xE5, 0xE6, 0xEB);
const WINDOW_BG: (u8, u8, u8) = (0xF5, 0xF6, 0xF8);

/// 传输表状态列的 x 范围（名称 150 + 间距 6，从卡内容左缘 x=22 起）。
const STATE_X: (u32, u32) = (178, 298);
/// 发送按钮所在中列的 x 范围（右卡左缘 570 减间距，往里收 1px 避开接缝）。
const BUTTONS_X: (u32, u32) = (441, 559);
/// 发送按钮中列的 y 范围（浏览器区 y=54..394，往里收 2px）。
const BUTTONS_Y: (u32, u32) = (56, 392);

/// 第 `row` 行（0 起）的 y 范围：行从 y=488 起每行 40 高，往里收 4px，
/// 少量坐标漂移不至于跨行。
fn row_y(row: u32) -> (u32, u32) {
    let top = 488 + row * 40;
    (top + 4, top + 36)
}

/// 三个本机条目（第一个勾选，是发送可行的样例来源之一）。
fn sample_local() -> Vec<BrowserEntry> {
    vec![
        BrowserEntry {
            name: "季度报告.docx".into(),
            is_dir: false,
            size: "12.3 KB".into(),
            modified: "2026-12-21 09:30".into(),
            selected: true,
        },
        BrowserEntry {
            name: "会议纪要".into(),
            is_dir: true,
            size: "".into(),
            modified: "2026-12-20 18:00".into(),
            selected: false,
        },
        BrowserEntry {
            name: "安装包.zip".into(),
            is_dir: false,
            size: "48.1 MB".into(),
            modified: "2026-12-19 11:05".into(),
            selected: false,
        },
    ]
}

/// 两个远程条目（第一个勾选）。
fn sample_remote() -> Vec<BrowserEntry> {
    vec![
        BrowserEntry {
            name: "设计稿.png".into(),
            is_dir: false,
            size: "2.4 MB".into(),
            modified: "2026-12-22 08:12".into(),
            selected: true,
        },
        BrowserEntry {
            name: "归档".into(),
            is_dir: true,
            size: "".into(),
            modified: "2026-12-18 15:40".into(),
            selected: false,
        },
    ]
}

/// 四行传输：传输中 40%、已发送、已接收、失败——界面的六种状态里
/// 覆盖了全部四种画面（进度条、两种 ✓、失败红）。
fn sample_transfers() -> Vec<TransferRow> {
    vec![
        TransferRow {
            name: "演示视频.mp4".into(),
            state: "传输中".into(),
            progress: 0.4,
            done: false,
            ok: false,
            size: "1.2 GB".into(),
            send_path: "C:\\Users\\demo\\Videos\\演示视频.mp4".into(),
            recv_path: "D:\\接收\\YQdesk\\演示视频.mp4".into(),
            running: true,
            has_location: false,
        },
        TransferRow {
            name: "合同.pdf".into(),
            state: "已发送".into(),
            progress: 1.0,
            done: true,
            ok: true,
            size: "340 KB".into(),
            send_path: "C:\\Users\\demo\\Documents\\合同.pdf".into(),
            recv_path: "D:\\接收\\YQdesk\\合同.pdf".into(),
            running: false,
            has_location: true,
        },
        TransferRow {
            name: "运行日志.txt".into(),
            state: "已接收".into(),
            progress: 1.0,
            done: true,
            ok: false,
            size: "8 KB".into(),
            send_path: "D:\\资料\\运行日志.txt".into(),
            recv_path: "C:\\Users\\demo\\Downloads\\YQdesk\\运行日志.txt".into(),
            running: false,
            has_location: true,
        },
        TransferRow {
            name: "备份.iso".into(),
            state: "失败".into(),
            progress: 0.1,
            done: false,
            ok: false,
            size: "4.0 GB".into(),
            send_path: "C:\\Users\\demo\\Backup\\备份.iso".into(),
            recv_path: "D:\\接收\\YQdesk\\备份.iso".into(),
            running: false,
            has_location: true,
        },
    ]
}

/// 建好并喂满样例数据的文件传输窗口（1000×700，缩放系数 1）。
fn file_window() -> (FileWindowHandle, Rc<MinimalSoftwareWindow>) {
    let handle = FileWindowHandle::new().unwrap();
    handle.set_title_text("文件传输".into());
    handle.set_local_entries(sample_local());
    handle.set_local_path("C:\\Users\\demo\\Documents".into());
    handle.set_local_loading(false);
    handle.set_remote_entries(sample_remote());
    handle.set_remote_path("D:\\资料".into());
    handle.set_remote_loading(false);
    handle.set_transfers(sample_transfers());
    handle.set_transfer_summary("已发送 2 个文件".into());
    handle.set_sending_possible(true);
    handle.set_pulling_possible(true);
    // 快照的逻辑尺寸：1000×700（无头平台的缩放系数是 1，逻辑像素即物理像素）。
    if let Some(ui) = handle.component().upgrade() {
        ui.window()
            .set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
    }
    handle.show().unwrap();
    let window = last_window();
    assert_eq!(window.scale_factor(), 1.0);
    (handle, window)
}

/// `YQ_UI_SNAPSHOT_DIR` 设置了就写一张 PNG。
fn save(name: &str, image: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) {
    if let Some(dir) = snapshot_dir() {
        save_png(&dir, name, image);
    }
}

#[test]
fn the_file_window_draws_the_reference_layout() {
    on_ui_thread(|| {
        let (handle, window) = file_window();
        let image = render(&window);
        save("file-window.png", &image);

        // 底色铺满画面（渲染管线是活的；同 ui_snapshots 的 sanity check）。
        let background = count_color(&image, WINDOW_BG.0, WINDOW_BG.1, WINDOW_BG.2, 1, None);
        assert!(
            background > (WIDTH * HEIGHT) as usize / 10,
            "窗口底色没有铺满画面（{background} 个）"
        );

        // 1. 「传输中」行的进度条：状态列里有主色蓝的填充（40% 的样例进度）。
        let (y0, y1) = row_y(0);
        let bar = count_color_in(&image, (STATE_X.0, STATE_X.1, y0, y1), PRIMARY, 2);
        assert!(bar > 0, "传输中行没有画出进度条填充（状态列蓝 {bar} 个）");

        // 2. 「✓ 已发送」用主色蓝、「✓ 已接收」用在线绿（参考 §7）。
        let (y0, y1) = row_y(1);
        let sent = count_color_in(&image, (STATE_X.0, STATE_X.1, y0, y1), PRIMARY, 2);
        assert!(sent > 0, "已发送行的 ✓ 不是主色蓝（状态列蓝 {sent} 个）");
        let (y0, y1) = row_y(2);
        let recv = count_color_in(&image, (STATE_X.0, STATE_X.1, y0, y1), ONLINE, 2);
        assert!(recv > 0, "已接收行的 ✓ 不是在线绿（状态列绿 {recv} 个）");

        // 3. 「失败」行用危险红（状态字与进度条都是）。
        let (y0, y1) = row_y(3);
        let failed = count_color_in(&image, (STATE_X.0, STATE_X.1, y0, y1), DANGER, 2);
        assert!(failed > 0, "失败行没有用危险红（状态列红 {failed} 个）");

        // 4. 两个发送按钮都可用：中列里出现主色蓝（两个按钮的底）。
        let enabled = count_color_in(
            &image,
            (BUTTONS_X.0, BUTTONS_X.1, BUTTONS_Y.0, BUTTONS_Y.1),
            PRIMARY,
            2,
        );
        assert!(
            enabled > 2000,
            "发送按钮可用时不是主色蓝（中列蓝 {enabled} 个）"
        );

        // sending-possible 翻假：只有「发送 →」变禁用灰，勾选在远程一侧的
        // 「← 发送」照旧是主色——两个旗子互不牵连。
        handle.set_sending_possible(false);
        let disabled_image = render(&window);
        save("file-window-send-disabled.png", &disabled_image);
        // 翻假必须真的改变了画面（按钮换色，不是白改一个属性）。
        assert!(
            !buffers_equal(&image, &disabled_image),
            "sending-possible 翻假后画面没有变化"
        );
        let disabled = count_color_in(
            &disabled_image,
            (BUTTONS_X.0, BUTTONS_X.1, BUTTONS_Y.0, BUTTONS_Y.1),
            DISABLED_BG,
            0,
        );
        assert!(
            disabled > 1500,
            "sending-possible 为假时发送按钮不是禁用灰（中列禁用灰 {disabled} 个）"
        );
        let still_enabled = count_color_in(
            &disabled_image,
            (BUTTONS_X.0, BUTTONS_X.1, BUTTONS_Y.0, BUTTONS_Y.1),
            PRIMARY,
            2,
        );
        assert!(
            still_enabled > 1500,
            "pulling-possible 没有保住「← 发送」的主色（中列蓝 {still_enabled} 个）"
        );
    });
}

/// 评审 R1 的证明：路径框在用户打过字之后仍然听 setter 的。
/// 「打字」用框自己的两向镜子写进 path-box（TextInput 内部写入 text 走的
/// 就是这同一个属性——两向绑定的另一半），随后调 setter，框必须跟着
/// Rust 的真值走；旧的一向绑定在这里就会死掉（第一次写入摧毁绑定）。
/// Slint 的 changed 回调不同步：属性变化把处理器排进线程本地队列，由事件
/// 循环的每一拍冲刷（绘制前也冲一次，所以画面上框总是对的）；测试里
/// 手动 `update_timers_and_animations()` 打这一拍。
#[test]
fn the_path_box_follows_rust_after_a_manual_edit() {
    on_ui_thread(|| {
        let handle = FileWindowHandle::new().unwrap();
        let ui = handle.component().upgrade().unwrap();
        // setter 进来的路径经 changed 流进框。
        handle.set_local_path("C:\\first".into());
        slint::platform::update_timers_and_animations();
        assert_eq!(ui.get_local_path_box(), "C:\\first");
        // 模拟用户打字（框的内部写入）：框变，Rust 的 local-path 不动。
        ui.set_local_path_box("C:\\first\\part".into());
        slint::platform::update_timers_and_animations();
        assert_eq!(ui.get_local_path_box(), "C:\\first\\part");
        // setter 再写：框必须跟上（R1 修的就是这一步）。
        handle.set_local_path("C:\\canonical".into());
        slint::platform::update_timers_and_animations();
        assert_eq!(ui.get_local_path_box(), "C:\\canonical");
    });
}

/// 裁决 R-2B-13 的接口件：「返回」的可用旗是 Rust 供的，默认（空历史）
/// 为假——按钮天生禁用；Rust 翻真才可用。历史本身的进退在 Task 10 的
/// 接线里钉（file_transfer_logic）。
#[test]
fn the_back_button_starts_disabled_and_follows_the_history_flag() {
    on_ui_thread(|| {
        let handle = FileWindowHandle::new().unwrap();
        let ui = handle.component().upgrade().unwrap();
        // 空历史：两侧都禁用。
        assert!(!ui.get_local_can_back());
        assert!(!ui.get_remote_can_back());
        // Rust 喂旗：按钮可用位跟着真值走。
        handle.set_local_can_back(true);
        handle.set_remote_can_back(true);
        assert!(ui.get_local_can_back());
        assert!(ui.get_remote_can_back());
        handle.set_local_can_back(false);
        assert!(!ui.get_local_can_back());
    });
}
