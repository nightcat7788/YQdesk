//! 主窗口各状态的截图与像素断言，全部无窗口（`MinimalSoftwareWindow` +
//! 软件渲染，见 `common/snapshots.rs`）。快照不只是留影：四条断言盯住
//! 参考稿的关键视觉——
//! 1. 侧边栏当前项左边的主色竖条；
//! 2. 验证码遮盖时画的是圆点：换一组数字画面一字不变，显示时才变；
//! 3. 「连接」按钮在伙伴 ID 为空时是灰的、填了才变主色蓝；
//! 4. 授权提示是模态：盖住页面、收起后恢复原样。
//!
//! PNG 写到环境变量 `YQ_UI_SNAPSHOT_DIR` 指的目录（未设置则只断言不写）。
//! 样例数据都是假的：票据文本不指向任何真实节点。

#[path = "common/snapshots.rs"]
mod snapshots;

use std::rc::Rc;

use slint::{ComponentHandle as _, platform::software_renderer::MinimalSoftwareWindow};

use yq_app_desktop::controller::{center_items, shortcut_items};
use yq_app_desktop::ui::{DeviceItem, MainWindowHandle, RecentDeviceItem, StreamWindow};

use snapshots::{
    HEIGHT, WIDTH, buffers_equal, count_color, count_color_in, last_window, on_ui_thread, render,
    save_png, snapshot_dir,
};

/// 主题里的主色蓝（#3370FF）、窗口底色（#F5F6F8）、提示条底（#E8F3FF），
/// 断言直接引用同一组值。
const PRIMARY: (u8, u8, u8) = (0x33, 0x70, 0xFF);
const WINDOW_BG: (u8, u8, u8) = (0xF5, 0xF6, 0xF8);
const HINT_BG: (u8, u8, u8) = (0xE8, 0xF3, 0xFF);
/// 串流窗口深色 HUD 底色（#1E2024）、红色断开按钮（#E5484D）、在线绿（#34C724）。
const HUD_DARK: (u8, u8, u8) = (0x1E, 0x20, 0x24);
const HUD_DANGER: (u8, u8, u8) = (0xE5, 0x48, 0x4D);
const ONLINE: (u8, u8, u8) = (0x34, 0xC7, 0x24);

/// 票据行里二维码方块（96×96）的中心：默认不画方块，中心应全是票据行底色。
const QR_CENTRE: (u32, u32) = (725, 336);

/// 「允许他人远程协助」开关在画面上的位置（本设备卡片标题行的右端，
/// 约 x=908..944、y=161..179）。区域约定同 count_color_in：(x0, x1, y0, y1)。
const TOGGLE_REGION: (u32, u32, u32, u32) = (860, 968, 140, 200);

/// 「复制并分享」按钮在画面上的位置（本设备卡片正文行的右端，约
/// x=723..816、y=205..245）。区域约定同 count_color_in：(x0, x1, y0, y1)。
const SHARE_REGION: (u32, u32, u32, u32) = (700, 830, 195, 260);

/// 一台在线的 Windows 设备（设备页用）。
fn sample_devices(controlled: bool) -> Vec<DeviceItem> {
    vec![DeviceItem {
        id: "dev-1".into(),
        name: "公司电脑".into(),
        platform: "windows".into(),
        online: true,
        controlled,
    }]
}

/// 远程协助页的样例窗口（参考 §2 的画面：样例 ID、遮盖的验证码、假票据）。
/// 返回句柄和它用的软件窗口。
fn assist_window() -> (MainWindowHandle, Rc<MinimalSoftwareWindow>) {
    let handle = MainWindowHandle::new().unwrap();
    handle.set_page("assist".into());
    handle.set_devices(sample_devices(false));
    handle.set_selected_device(String::new());
    handle.set_device_name("公司电脑".into());
    handle.set_device_id("293874622".into());
    handle.set_device_code("12345678".into());
    handle.set_code_visible(false);
    handle.set_allow_remote(true);
    handle.set_ticket("YQ1.c2FtcGxlLXRpY2tldC1zYW1wbGU=".into());
    handle.set_product_version("0.1.0".into());
    handle.set_settings_section("machine".into());
    handle.set_prompting(false);
    handle.set_assist_hint(String::new());
    handle.set_partner_id(String::new());
    handle.set_partner_code(String::new());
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
fn the_selected_sidebar_row_draws_its_blue_bar() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let image = render(&window);
        save("assist.png", &image);
        // 当前导航项（远程协助）左边有一条 3px 主色竖条：侧边栏内边距是 8px，
        // 竖条就在最左 16 列里。底色和卡片都不是主色，这个断言只对竖条成立。
        let bar = count_color(&image, PRIMARY.0, PRIMARY.1, PRIMARY.2, 2, Some(16));
        assert!(
            bar > 0,
            "侧边栏当前项没有主色竖条（最左 16 列数到 {bar} 个）"
        );
        // 票据二维码本计划从不设置：方块的中心上应该只有票据行的底色
        // （Theme.window-bg）。「连接票据（局域网直连）」这一行没画出来时，
        // 这个位置是卡片白或别的什么，同样失败。
        let row_bg = count_color_in(
            &image,
            (
                QR_CENTRE.0 - 5,
                QR_CENTRE.0 + 5,
                QR_CENTRE.1 - 5,
                QR_CENTRE.1 + 5,
            ),
            WINDOW_BG,
            2,
        );
        assert!(
            row_bg >= 90,
            "票据行的二维码方块不该默认画出（中心 10×10 里行底色 {row_bg} 个）"
        );
        // 「允许他人远程协助」的开关（Task 11 起可点）不许说谎：被控端今天
        // 恒为允许（喂进来的 true），轨道就是主色蓝，不是灰的「关」。
        let toggle_on = count_color_in(&image, TOGGLE_REGION, PRIMARY, 2);
        assert!(
            toggle_on > 100,
            "开关没有显示喂进来的允许状态（区域里主色只有 {toggle_on} 个）"
        );
        // 「复制并分享」（Task 11 起可点：ID 与验证码已是本任务的数据）：
        // 按钮呈现可用态的白底（#FFFFFF），不再是禁用灰。容差 2：按钮文字
        // 与边线（#E5E7EB）不算白。
        let share = count_color_in(&image, SHARE_REGION, (255, 255, 255), 2);
        assert!(
            share > 1000,
            "复制并分享没有呈现可用态（区域里按钮白只有 {share} 个）"
        );
        // 同一个禁用的开关，值翻成假也要跟着灰——两个方向都 pin 住。轨道
        // 的换色有 120ms 的动画：等它走完再渲染（无头环境要手动跑定时器）。
        handle.set_allow_remote(false);
        std::thread::sleep(std::time::Duration::from_millis(150));
        slint::platform::update_timers_and_animations();
        let toggle_off = count_color_in(&render(&window), TOGGLE_REGION, PRIMARY, 2);
        assert!(
            toggle_off == 0,
            "开关没有跟随假值变灰（区域里还有 {toggle_off} 个主色像素）"
        );
    });
}

#[test]
fn the_masked_code_hides_the_digits() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        // 遮盖时换一组验证码再渲染：画面必须一字不差——遮盖行画的是圆点，
        // 不是数字本身。
        let masked_a = render(&window);
        save("assist.png", &masked_a);
        handle.set_device_code("87654321".into());
        let masked_b = render(&window);
        handle.set_code_visible(true);
        let revealed = render(&window);
        save("assist-revealed.png", &revealed);
        assert!(
            buffers_equal(&masked_a, &masked_b),
            "遮盖行画出了验证码本身：换一组数字画面就变了"
        );
        assert!(
            !buffers_equal(&masked_a, &revealed),
            "code-visible 没有改变验证码那一行"
        );
    });
}

#[test]
fn the_connect_button_turns_blue_with_a_partner_id() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let empty = render(&window);
        handle.set_partner_id("YQ1.c2FtcGxlLXRpY2tldA==".into());
        let filled = render(&window);
        save("assist-partner.png", &filled);
        // 主色像素只在「连接」按钮上增减（侧边栏竖条、开关两轮同值相抵）：
        // 填了伙伴 ID 之后必须多出按钮面积量级的主色。
        let grey = count_color(&empty, PRIMARY.0, PRIMARY.1, PRIMARY.2, 2, None);
        let blue = count_color(&filled, PRIMARY.0, PRIMARY.1, PRIMARY.2, 2, None);
        assert!(
            blue > grey + 1000,
            "「连接」按钮没有随伙伴 ID 变主色蓝（空 {grey} 个，填后 {blue} 个）"
        );
    });
}

/// 「本机正在被远程控制」是窗口级的事实（本机自己的被控会话），与设备页
/// 的「被控中」（选中设备正被本机控制）分开：前者在远程协助页压一条横条，
/// 后者只在选中设备 controlled 时出现在设备页。两个位各管各的页面。
#[test]
fn the_window_being_controlled_bar_is_a_fact_of_its_own() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let plain = render(&window);
        let plain_bar = count_color(&plain, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        handle.set_being_controlled(true);
        let controlled = render(&window);
        save("assist-being-controlled.png", &controlled);
        // 远程协助页出现「本机正在被远程控制」的横条：提示条底色的像素
        // 多出一根横条的量（横条约 660×44 ≈ 29000 个）。
        let bar = count_color(&controlled, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        assert!(
            bar > plain_bar + 10000,
            "being-controlled 没有在远程协助页压出横条（前 {plain_bar} 个，后 {bar} 个）"
        );
        // 另一个事实不受牵连：选中设备没有被本机控制时，设备页不出现
        // 「被控中」的信息条——哪怕本机正在被远程控制。
        handle.set_page("devices".into());
        handle.set_selected_device("dev-1".into());
        let device_page = render(&window);
        let device_bar = count_color(&device_page, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        assert!(
            device_bar < 1000,
            "窗口级的被控事实泄漏到了未被控设备的页面（{device_bar} 个提示底像素）"
        );
        // 设备自己的 controlled 照旧点亮设备页的信息条。
        handle.set_devices(sample_devices(true));
        let device_controlled = render(&window);
        save("device-controlled.png", &device_controlled);
        let lit = count_color(&device_controlled, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        assert!(
            lit > 10000,
            "选中设备的 controlled 没有点亮设备页的「被控中」信息条（{lit} 个）"
        );
    });
}

/// 提示条要容得下长句：一行放不下就折行，不许省略号截断；且「关闭自动识别」
/// 链接仅在剪贴板自动识别提示（`set_autofill_hint`）时显示，普通连接错误不显示。
#[test]
fn the_hint_bar_wraps_the_long_hint() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        handle.set_autofill_hint("已根据剪贴板自动填入连接票据".into());
        let short = render(&window);
        // 剪贴板自动识别提示右侧应出现主色蓝「关闭自动识别」链接。
        let autofill_link = count_color_in(&short, (840, 960, 490, 560), PRIMARY, 4);
        assert!(
            autofill_link > 20,
            "剪贴板自动识别提示应显示「关闭自动识别」链接（蓝像素 {autofill_link} 个）"
        );
        handle.set_assist_hint(
            "按设备 ID 连接需要自建目录服务器：请先在 设置 › 网络 中填入服务器地址与注册码，或者直接把对方的连接票据粘贴到“伙伴的设备ID”里。".into(),
        );
        let long = render(&window);
        save("assist-hint.png", &long);
        let short_bar = count_color(&short, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        let long_bar = count_color(&long, HINT_BG.0, HINT_BG.1, HINT_BG.2, 2, None);
        assert!(
            long_bar > short_bar + 5000,
            "长提示没有折行（短提示 {short_bar} 个提示底像素，长提示 {long_bar} 个）"
        );
        // 普通连接错误提示不应显示「关闭自动识别」链接。
        let error_link = count_color_in(&long, (840, 960, 490, 570), PRIMARY, 4);
        assert_eq!(
            error_link, 0,
            "普通连接提示不应显示「关闭自动识别」链接（蓝像素 {error_link} 个）"
        );
    });
}

/// 连接的一次只许一个要有出口：连接流程收场（成功与失败都算）后，收尾
/// 路径放行旗子，并把仍挂着的「已发起」提示清掉；不是那句话的提示不动。
/// Task 10 起连接在主进程里跑（裁决 R-2A-8），旧的子进程看护由
/// `finish_connect_flight` 替代——这段测试钉的是新形状：不跑流程，直接
/// 验证收尾函数对旗、标记与提示的三件事。跑在界面线程上：dispatch 在本
/// 线程就地执行，等待是毫秒级的事。
#[test]
fn the_connect_flight_releases_when_the_connection_ends() {
    on_ui_thread(|| {
        let (handle, _window) = assist_window();
        let flight = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let controlling = std::sync::Arc::new(std::sync::Mutex::new(Some("123456789".to_string())));

        // 提示还挂着「已发起」：流程收场 → 旗放行 + controlled 标记清掉 +
        // 提示清空。
        handle.set_assist_hint(yq_app_desktop::controlled::CONNECT_BUSY_HINT.into());
        yq_app_desktop::controlled::finish_connect_flight(&flight, &controlling, &handle, true);
        assert!(
            !flight.load(std::sync::atomic::Ordering::Acquire),
            "连接收场了，single-flight 旗还没有放行"
        );
        assert!(
            controlling.lock().expect("window alive").is_none(),
            "目录会话的 controlled 标记在收场后还在"
        );
        let hint = handle
            .component()
            .upgrade()
            .expect("window alive")
            .get_assist_hint();
        assert_eq!(hint, "", "「已发起」提示在连接收场后还在");

        // 别的提示不归这条连接管：旗照常放行，提示原样。
        handle.set_assist_hint("别的提示".into());
        let flight_two = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        yq_app_desktop::controlled::finish_connect_flight(
            &flight_two,
            &controlling,
            &handle,
            false,
        );
        assert!(!flight_two.load(std::sync::atomic::Ordering::Acquire));
        let hint = handle
            .component()
            .upgrade()
            .expect("window alive")
            .get_assist_hint();
        assert_eq!(hint, "别的提示", "收尾路径动到了别人的提示");
    });
}

#[test]
fn the_prompt_covers_the_page_and_restores_it() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let page = render(&window);
        handle.set_prompt_text("来源：ab12cd34…ef78\n请求的权限：可控制".into());
        handle.set_trust_offered(true);
        handle.set_prompting(true);
        let prompted = render(&window);
        save("prompt.png", &prompted);
        assert!(
            !buffers_equal(&page, &prompted),
            "prompting 没有改变画面：提示没有盖上"
        );
        // 提示框的白卡片盖在窗口中央（页面底色 #F5F6F8 不是纯白）。
        let whites = count_color_in(
            &prompted,
            (
                WIDTH / 2 - 150,
                WIDTH / 2 + 150,
                HEIGHT / 2 - 100,
                HEIGHT / 2 + 100,
            ),
            (255, 255, 255),
            2,
        );
        assert!(whites > 100, "提示框没有盖在页面中央（白像素 {whites} 个）");
        // 收起后页面恢复原样。
        handle.set_prompting(false);
        let restored = render(&window);
        assert!(
            buffers_equal(&page, &restored),
            "提示收起后页面没有恢复原样"
        );
    });
}

/// 其余状态各留一张快照：设备页（在线 / 被控中）、全部设备的空状态、
/// 设置 › 关于。断言只盯「页面真的画了内容」（有卡片白、与上一状态不同），
/// 细看靠控制器翻 PNG。
#[test]
fn the_device_and_settings_states_render_their_snapshots() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        handle.set_page("devices".into());
        handle.set_selected_device("dev-1".into());
        let online = render(&window);
        save("device-online.png", &online);
        // 大卡片是壁纸的纯色占位：在线页的画面上必须有壁纸色。
        let wallpaper = count_color(&online, 0x4C, 0x7B, 0xE5, 2, None);
        assert!(
            wallpaper > 1000,
            "设备页没有画出壁纸占位卡片（{wallpaper} 个）"
        );

        handle.set_devices(sample_devices(true));
        let controlled = render(&window);
        save("device-controlled.png", &controlled);
        assert!(
            !buffers_equal(&online, &controlled),
            "被控中没有替换设备页的顶部（两幅画面相同）"
        );

        handle.set_selected_device(String::new());
        handle.set_devices(Vec::new());
        let empty = render(&window);
        save("devices-empty.png", &empty);
        assert!(!buffers_equal(&online, &empty), "空状态与设备页画面相同");

        handle.set_page("settings".into());
        handle.set_settings_section("about".into());
        let about = render(&window);
        save("settings-about.png", &about);
        // 关于页是一张白卡片：页面区域里必须有成片的白。
        let whites = count_color_in(&about, (0, WIDTH, 48, HEIGHT), (255, 255, 255), 2);
        assert!(
            whites > 1000,
            "设置 › 关于没有画出卡片（白像素 {whites} 个）"
        );
        assert!(!buffers_equal(&empty, &about), "设置页与空状态画面相同");
    });
}

/// 底色本身不该被当成内容：空画面的底就是窗口底色（sanity check，
/// 顺带验证渲染管线是活的）。
#[test]
fn the_window_background_fills_the_frame() {
    on_ui_thread(|| {
        let (_handle, window) = assist_window();
        let image = render(&window);
        let background = count_color(&image, WINDOW_BG.0, WINDOW_BG.1, WINDOW_BG.2, 1, None);
        assert!(
            background > (WIDTH * HEIGHT) as usize / 10,
            "窗口底色没有铺满画面（{background} 个）"
        );
    });
}

/// 关闭「允许他人远程协助」时，本设备卡片主体柔化灰显（保持可读），顶部开关变灰。
#[test]
fn the_local_device_card_dims_when_allow_remote_is_false() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let enabled = render(&window);
        handle.set_allow_remote(false);
        std::thread::sleep(std::time::Duration::from_millis(150));
        slint::platform::update_timers_and_animations();
        let disabled = render(&window);
        save("assist-disabled.png", &disabled);
        assert!(
            !buffers_equal(&enabled, &disabled),
            "关闭允许远程协助后卡片画面未变化"
        );
        // 卡片正文 ID 区（x=300..520, y=200..260）：启用时有深色字形，禁用时
        // opacity: 0.5 柔化，深色（< 60）像素明显减少。
        let dark_enabled = count_color_in(&enabled, (300, 520, 200, 260), (31, 35, 41), 25);
        let dark_disabled = count_color_in(&disabled, (300, 520, 200, 260), (31, 35, 41), 25);
        assert!(
            dark_enabled > dark_disabled,
            "关闭允许远程协助后本设备卡片主体没有柔化灰显（开 {dark_enabled}，关 {dark_disabled}）"
        );
    });
}

/// 最近连接卡片：空态不渲染占位噪音；填入 6 台（含超长名称）横向展示且不裁切。
#[test]
fn the_recent_devices_row_renders_up_to_six_and_hides_when_empty() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        let empty = render(&window);
        let empty_white = count_color_in(&empty, (280, 970, 580, 690), (255, 255, 255), 2);
        let recents = vec![
            RecentDeviceItem {
                id: "293874622".into(),
                display_id: "293\u{2009}874\u{2009}622".into(),
                name: "研发部超长名称工作站-Win11".into(),
                platform: "windows".into(),
                online: true,
            },
            RecentDeviceItem {
                id: "518203944".into(),
                display_id: "518\u{2009}203\u{2009}944".into(),
                name: "设计台 Mac".into(),
                platform: "macos".into(),
                online: true,
            },
            RecentDeviceItem {
                id: "774129005".into(),
                display_id: "774\u{2009}129\u{2009}005".into(),
                name: "测试机 Linux".into(),
                platform: "linux".into(),
                online: false,
            },
            RecentDeviceItem {
                id: "881029384".into(),
                display_id: "881\u{2009}029\u{2009}384".into(),
                name: "家用台式机".into(),
                platform: "windows".into(),
                online: true,
            },
            RecentDeviceItem {
                id: "662910483".into(),
                display_id: "662\u{2009}910\u{2009}483".into(),
                name: "财务笔记本".into(),
                platform: "windows".into(),
                online: true,
            },
            RecentDeviceItem {
                id: "110293847".into(),
                display_id: "110\u{2009}293\u{2009}847".into(),
                name: "演示机".into(),
                platform: "windows".into(),
                online: true,
            },
        ];
        handle.set_recent_devices(recents);
        handle.set_footer_status("目录在线 · 端到端加密".into(), true);
        let with_recents = render(&window);
        save("assist-recent.png", &with_recents);
        let filled_white = count_color_in(&with_recents, (280, 970, 580, 690), (255, 255, 255), 2);
        assert!(
            filled_white > empty_white + 5000,
            "最近连接卡片没有在底部渲染（空 {empty_white}，有 {filled_white}）"
        );
        // 侧栏底部状态脚标（x=0..250, y=650..700）画出在线绿点。
        let footer_dot = count_color_in(&with_recents, (0, 60, 650, 700), ONLINE, 4);
        assert!(
            footer_dot > 10,
            "侧栏底部状态脚标没有画出在线绿点（{footer_dot} 个）"
        );
    });
}

/// 设置 › 常规：「被远程控制时显示顶部提示条」开关卡片渲染。
#[test]
fn the_general_settings_renders_overlay_toggle() {
    on_ui_thread(|| {
        let (handle, window) = assist_window();
        handle.set_page("settings".into());
        handle.set_settings_section("general".into());
        handle.set_overlay_show(true);
        let img = render(&window);
        save("settings-general.png", &img);
        let toggle = count_color_in(&img, (800, 980, 70, 200), PRIMARY, 4);
        assert!(
            toggle > 100,
            "设置 › 常规没有渲染开启态的顶部提示条开关（蓝像素 {toggle} 个）"
        );
    });
}

/// 设置 › 网络与安全：注册成功/失败反馈横幅醒目着色，高对比自绘复选/单选与二级导航选中态清晰可辨。
#[test]
fn the_network_feedback_banner_and_security_selections_render_with_high_contrast() {
    const SUCCESS_BG: (u8, u8, u8) = (0xEC, 0xFD, 0xF3);
    const ERROR_BG: (u8, u8, u8) = (0xFE, 0xF2, 0xF2);
    const NAV_ACTIVE_BG: (u8, u8, u8) = (0xE1, 0xEC, 0xFF);

    on_ui_thread(|| {
        let (handle, window) = assist_window();
        handle.set_page("settings".into());
        handle.set_settings_section("network".into());

        // 二级导航当前选中「网络」：出现高对比浅蓝选中底（#E1ECFF）。
        let nav_idle = render(&window);
        let active_nav = count_color_in(&nav_idle, (260, 470, 48, 360), NAV_ACTIVE_BG, 3);
        assert!(
            active_nav > 1500,
            "设置页二级导航当前项缺少高对比浅蓝选中底（像素 {active_nav} 个）"
        );

        // 服务器注册成功：绿色横幅出现。
        handle.set_network_status(
            "已连接服务器并注册成功 · 本机设备ID：293 874 622".into(),
            "ok",
        );
        let ok_img = render(&window);
        save("settings-network-ok.png", &ok_img);
        let green_banner = count_color_in(&ok_img, (460, 980, 260, 470), SUCCESS_BG, 3);
        assert!(
            green_banner > 2000,
            "服务器注册成功未渲染绿色反馈横幅（绿底像素 {green_banner} 个）"
        );

        // 服务器注册失败：切换为红色错误横幅。
        handle.set_network_status("服务器拒绝了注册：检查服务器地址与注册码".into(), "error");
        let err_img = render(&window);
        save("settings-network-error.png", &err_img);
        let red_banner = count_color_in(&err_img, (460, 980, 260, 470), ERROR_BG, 3);
        assert!(
            red_banner > 2000,
            "服务器注册失败未渲染红色错误横幅（红底像素 {red_banner} 个）"
        );

        // 设置 › 安全：高对比自绘复选框与单选胶囊，多勾一项主色蓝像素显著增加。
        handle.set_settings_section("security".into());
        handle.set_security_mode(true, false, false);
        handle.set_security_refresh(yq_core::settings::CodeRefresh::AfterSession);
        let one_checked = render(&window);
        let blue_one = count_color_in(&one_checked, (460, 980, 80, 460), PRIMARY, 3);
        assert!(
            blue_one > 150,
            "安全页选中项未渲染主色蓝复选/单选标记（蓝像素 {blue_one} 个）"
        );

        handle.set_security_mode(true, true, false);
        let two_checked = render(&window);
        save("settings-security.png", &two_checked);
        let blue_two = count_color_in(&two_checked, (460, 980, 80, 460), PRIMARY, 3);
        assert!(
            blue_two > blue_one + 150,
            "多勾选一项后主色蓝标记像素未显著增加（1项 {blue_one}，2项 {blue_two}）"
        );
    });
}

// —— 串流窗口（PPDesk 风格深色居中悬浮胶囊 HUD、快捷键弹窗、关窗确认）——

fn stream_window(fullscreen: bool) -> (StreamWindow, Rc<MinimalSoftwareWindow>) {
    let ui = StreamWindow::new().unwrap();
    ui.window()
        .set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
    ui.set_connected(true);
    ui.set_peer_label("公司电脑".into());
    ui.set_signal("good".into());
    ui.set_session_time("00:02:01".into());
    ui.set_hud_telemetry("18 ms · 6.2 Mbps · 1080p · 60 fps · 直连".into());
    ui.set_hud_relay(false);
    ui.set_file_transfer_enabled(true);
    ui.set_fullscreen(fullscreen);
    ui.set_hud_pinned(!fullscreen);
    ui.set_clipboard_on(true);
    ui.set_shortcut_items(slint::ModelRc::from(std::rc::Rc::new(
        slint::VecModel::from(shortcut_items()),
    )));
    ui.set_center_items(slint::ModelRc::from(std::rc::Rc::new(
        slint::VecModel::from(center_items(&ui)),
    )));
    ui.show().unwrap();
    let window = last_window();
    assert_eq!(window.scale_factor(), 1.0);
    (ui, window)
}

/// 串流窗口：全画面（左上角不被遮挡）+ 居中深色悬浮胶囊 HUD + 右上角极简深色窗控；
/// 收起态仅留顶边居中极简 `⌄` 唤起标签；全屏默认纯画面，顶边唤起后悬出 HUD。
#[test]
fn the_stream_hud_renders_dark_centered_capsule_and_collapsed_pill() {
    on_ui_thread(|| {
        let (ui, window) = stream_window(false);
        let image = render(&window);
        save("stream-hud-windowed.png", &image);

        // 左上角 (0..60, 0..45) 是纯画面黑底，不被任何浅色整行顶条遮挡。
        let top_left_black = count_color_in(&image, (0, 60, 0, 45), (0, 0, 0), 2);
        assert!(
            top_left_black > 2500,
            "左上角远端画布被遮挡了（黑像素 {top_left_black} 个）"
        );
        // 顶部居中深色半透明胶囊 HUD（y=10..46）：有深色底、在线绿点、红色断开胶囊。
        let hud_dark = count_color_in(&image, (100, 880, 10, 46), HUD_DARK, 8);
        assert!(
            hud_dark > 8000,
            "居中深色胶囊 HUD 没有画出来（深色像素 {hud_dark} 个）"
        );
        let hud_dot = count_color_in(&image, (80, 260, 10, 46), ONLINE, 6);
        assert!(
            hud_dot > 20,
            "HUD 在线绿点没有画出来（绿像素 {hud_dot} 个）"
        );
        let hud_red = count_color_in(&image, (600, 880, 10, 46), HUD_DANGER, 10);
        assert!(
            hud_red > 200,
            "HUD 红色「断开」胶囊没有画出来（红像素 {hud_red} 个）"
        );
        // 右上角极简深色窗控胶囊 [—][□][✕]（x=890..992, y=12..44）。
        let win_ctrl = count_color_in(&image, (890, 992, 12, 44), HUD_DARK, 8);
        assert!(
            win_ctrl > 1000,
            "窗口化右上角极简深色窗控胶囊没有画出来（深色像素 {win_ctrl} 个）"
        );

        // 收起态：完整胶囊消失，仅留顶边居中极简 `⌄` 唤起标签。
        ui.set_hud_collapsed(true);
        let collapsed = render(&window);
        save("stream-hud-collapsed.png", &collapsed);
        let collapsed_left = count_color_in(&collapsed, (120, 420, 10, 46), HUD_DARK, 8);
        assert!(
            collapsed_left < 50,
            "收起态左侧仍残留完整胶囊（{collapsed_left} 个深色像素）"
        );
        let collapsed_tab = count_color_in(&collapsed, (468, 532, 4, 24), HUD_DARK, 8);
        assert!(
            collapsed_tab > 400,
            "收起态顶边居中唤起标签没有画出来（{collapsed_tab} 个深色像素）"
        );

        // 全屏且未唤起：纯画面，顶部既无 HUD 也无窗控胶囊。
        ui.set_hud_collapsed(false);
        ui.set_fullscreen(true);
        ui.set_hud_pinned(false);
        ui.set_toolbar_shown(false);
        let fs_clean = render(&window);
        let fs_top_black = count_color_in(&fs_clean, (0, WIDTH, 0, 50), (0, 0, 0), 2);
        assert!(
            fs_top_black > (WIDTH * 49) as usize,
            "全屏默认态顶部应纯画面（黑像素 {fs_top_black} 个）"
        );

        // 全屏顶边唤起（toolbar_shown = true）：悬出深色胶囊 HUD，且无右上角窗控胶囊。
        ui.set_toolbar_shown(true);
        let fs_shown = render(&window);
        save("stream-hud-fullscreen.png", &fs_shown);
        let fs_hud = count_color_in(&fs_shown, (100, 900, 10, 46), HUD_DARK, 8);
        assert!(
            fs_hud > 8000,
            "全屏唤起后深色胶囊 HUD 没有画出来（{fs_hud} 个）"
        );
        let fs_corner = count_color_in(&fs_shown, (920, 995, 10, 46), (0, 0, 0), 2);
        assert!(
            fs_corner > 2400,
            "全屏下不应绘制右上角窗控胶囊（黑像素 {fs_corner} 个）"
        );
    });
}

/// 快捷键弹出菜单、更多弹出菜单与活跃会话关窗确认深色弹窗渲染断言。
#[test]
fn the_stream_popovers_and_close_confirm_render_in_dark_theme() {
    on_ui_thread(|| {
        let (ui, window) = stream_window(false);

        // 1. 快捷键弹出菜单（⌨ ▾）
        ui.set_active_popover("shortcuts".into());
        let sc_img = render(&window);
        save("stream-shortcuts-popover.png", &sc_img);
        let sc_panel = count_color_in(&sc_img, (320, 680, 54, 360), HUD_DARK, 6);
        assert!(
            sc_panel > 20000,
            "快捷键深色弹出面板没有画出来（深色像素 {sc_panel} 个）"
        );

        // 2. 更多弹出菜单（更多 ▾，含信任/相对鼠标/统计面板等勾选）
        ui.set_stats_shown(true);
        ui.set_panel_text("路径  直连\n往返  18.0 ms\n帧率  60.0 fps".into());
        ui.set_security_trusted(true);
        ui.set_security_note("ab12cd34…ef78 · 身份已固定".into());
        ui.set_center_items(slint::ModelRc::from(std::rc::Rc::new(
            slint::VecModel::from(center_items(&ui)),
        )));
        ui.set_active_popover("more".into());
        let more_img = render(&window);
        save("stream-more-popover.png", &more_img);
        let more_panel = count_color_in(&more_img, (320, 680, 54, 340), HUD_DARK, 6);
        assert!(
            more_panel > 15000,
            "更多深色弹出面板没有画出来（深色像素 {more_panel} 个）"
        );
        let check_blue = count_color_in(&more_img, (340, 640, 54, 340), PRIMARY, 6);
        assert!(
            check_blue > 8,
            "更多弹出面板的勾选项没有画出主色勾（蓝像素 {check_blue} 个）"
        );

        // 3. 活跃会话关窗确认深色模态弹窗
        ui.set_active_popover(String::new().into());
        ui.set_stats_shown(false);
        ui.set_close_confirm_shown(true);
        let confirm_img = render(&window);
        save("stream-close-confirm.png", &confirm_img);
        let modal_card = count_color_in(&confirm_img, (320, 680, 260, 440), HUD_DARK, 6);
        assert!(
            modal_card > 15000,
            "关窗确认深色弹窗没有居中画出来（深色像素 {modal_card} 个）"
        );
        let modal_danger = count_color_in(&confirm_img, (480, 670, 340, 430), HUD_DANGER, 10);
        assert!(
            modal_danger > 1000,
            "关窗确认弹窗缺少红色「断开并关闭」按钮（红像素 {modal_danger} 个）"
        );
    });
}
